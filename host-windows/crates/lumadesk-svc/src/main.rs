//! LumaDesk Session 0 SYSTEM Windows Service (`lumadesk-svc.exe`, V5 M4).
//! Responsibilities:
//! 1. `--install` / `--uninstall`: Registers/removes the `LumaDeskSvc` auto-start Windows Service.
//! 2. Native Windows SCM (`StartServiceCtrlDispatcherW`) lifecycle management.
//! 3. DACL-hardened Named Pipe IPC server (`\\.\pipe\lumadesk-ipc-v1`) handling `send_sas`
//!    via dynamic `sas.dll::SendSAS(FALSE)` for genuine remote `Ctrl + Alt + Del` on Lock Screen!
//! 4. Active console session monitor (`WTSGetActiveConsoleSessionId`) with `winlogon.exe` token
//!    duplication helper for supervising the interactive desktop agent across Lock Screen & UAC.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tracing::{error, info, warn};
use windows::core::{s, w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, LocalFree, BOOL, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, NO_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityIdentification, TokenPrimary, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    ReadFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSGetActiveConsoleSessionId, WTSQueryUserToken,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE,
    SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, OpenProcess, OpenProcessToken, CREATE_NEW_CONSOLE,
    PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, STARTUPINFOW,
};

const SERVICE_NAME: PCWSTR = w!("LumaDeskSvc");
const SERVICE_DISPLAY: PCWSTR = w!("Strata Remote 系统服务");
const IPC_PIPE_NAME: PCWSTR = w!(r"\\.\pipe\lumadesk-ipc-v1");

static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: Mutex<usize> = Mutex::new(0);

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--install") {
        install_service()?;
        info!("LumaDeskSvc installed successfully.");
        return Ok(());
    }
    if args.iter().any(|a| a == "--uninstall") {
        uninstall_service()?;
        info!("LumaDeskSvc uninstalled successfully.");
        return Ok(());
    }
    if args.iter().any(|a| a == "--console") {
        info!("Running lumadesk-svc in foreground --console mode (Ctrl+C to stop)...");
        run_service_workers();
        return Ok(());
    }

    // Standard Windows SCM Service Dispatcher entry
    unsafe {
        let mut svc_name_buf: Vec<u16> = "LumaDeskSvc\0".encode_utf16().collect();
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(svc_name_buf.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR::null(),
                lpServiceProc: None,
            },
        ];
        if let Err(e) = StartServiceCtrlDispatcherW(table.as_ptr()) {
            warn!(
                "StartServiceCtrlDispatcherW failed ({e}); run with --install, --uninstall, or --console"
            );
        }
    }
    Ok(())
}

fn install_service() -> Result<()> {
    unsafe {
        let exe = std::env::current_exe().context("resolve current exe")?;
        let bin_path: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
        let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
            .context("OpenSCManagerW failed (run as Administrator)")?;
        let svc_res = CreateServiceW(
            scm,
            SERVICE_NAME,
            SERVICE_DISPLAY,
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(bin_path.as_ptr()),
            None,
            None,
            None,
            None,
            None,
        );
        match svc_res {
            Ok(svc) => {
                let _ = CloseServiceHandle(svc);
            }
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(anyhow!("CreateServiceW failed: {e}"));
            }
        }
        let _ = CloseServiceHandle(scm);
        Ok(())
    }
}

fn uninstall_service() -> Result<()> {
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
            .context("OpenSCManagerW failed (run as Administrator)")?;
        let svc = OpenServiceW(scm, SERVICE_NAME, SERVICE_ALL_ACCESS)
            .context("OpenServiceW failed")?;
        let mut status = SERVICE_STATUS::default();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
        let del = DeleteService(svc);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        del.context("DeleteService failed")?;
        Ok(())
    }
}

fn report_status(state: SERVICE_STATUS_CURRENT_STATE, wait_hint_ms: u32) {
    let raw = *STATUS_HANDLE.lock().unwrap();
    if raw == 0 {
        return;
    }
    let handle = SERVICE_STATUS_HANDLE(raw as *mut c_void);
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: NO_ERROR.0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    unsafe {
        let _ = SetServiceStatus(handle, &st);
    }
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report_status(SERVICE_STOP_PENDING, 3000);
            STOP_SIGNAL.store(true, Ordering::SeqCst);
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => NO_ERROR.0,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    if let Ok(h) = RegisterServiceCtrlHandlerExW(SERVICE_NAME, Some(service_ctrl_handler), None) {
        *STATUS_HANDLE.lock().unwrap() = h.0 as usize;
        report_status(SERVICE_START_PENDING, 2000);
        report_status(SERVICE_RUNNING, 0);
        run_service_workers();
        report_status(SERVICE_STOPPED, 0);
    }
}

fn run_service_workers() {
    let pipe_thread = thread::Builder::new()
        .name("lumadesk-svc-ipc".to_string())
        .spawn(run_dacl_named_pipe_server)
        .ok();

    let mut last_console_session = u32::MAX;
    while !STOP_SIGNAL.load(Ordering::Relaxed) {
        let active_session = unsafe { WTSGetActiveConsoleSessionId() };
        if active_session != 0xFFFF_FFFF && active_session != last_console_session {
            info!("Active console session changed: {last_console_session} -> {active_session}");
            last_console_session = active_session;
            if let Err(e) = ensure_host_running_in_session(active_session) {
                warn!("Session {active_session} agent launch skipped/deferred: {e}");
            }
        }
        thread::sleep(Duration::from_secs(2));
    }

    if let Some(th) = pipe_thread {
        let _ = th.join();
    }
}

/// Hosts `\\.\pipe\lumadesk-ipc-v1` with an explicit SDDL DACL allowing SYSTEM, Admins,
/// and Authenticated Interactive Users while rejecting anonymous / network callers.
fn run_dacl_named_pipe_server() {
    let sddl = w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)");
    while !STOP_SIGNAL.load(Ordering::Relaxed) {
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            let has_sd = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .is_ok();

            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: BOOL(0),
            };

            let pipe = CreateNamedPipeW(
                IPC_PIPE_NAME,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                if has_sd { Some(&sa) } else { None },
            );

            if has_sd && !sd.0.is_null() {
                let _ = LocalFree(HLOCAL(sd.0));
            }

            if pipe == INVALID_HANDLE_VALUE {
                thread::sleep(Duration::from_millis(500));
                continue;
            }

            if ConnectNamedPipe(pipe, None).is_ok() {
                let mut buf = [0u8; 512];
                let mut read = 0u32;
                if ReadFile(pipe, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
                    let msg = String::from_utf8_lossy(&buf[..read as usize]);
                    if msg.contains("send_sas") {
                        info!("Received IPC send_sas request -> calling sas.dll::SendSAS(FALSE)");
                        trigger_ctrl_alt_del();
                    }
                }
                let _ = DisconnectNamedPipe(pipe);
            }
            let _ = CloseHandle(pipe);
        }
    }
}

/// Dynamically invokes Windows `sas.dll::SendSAS(FALSE)` for genuine Lock Screen `Ctrl+Alt+Del`.
pub fn trigger_ctrl_alt_del() {
    unsafe {
        let Ok(lib) = LoadLibraryW(w!("sas.dll")) else {
            error!("LoadLibraryW(sas.dll) failed");
            return;
        };
        if let Some(sym) = GetProcAddress(lib, s!("SendSAS")) {
            type SendSasFn = unsafe extern "system" fn(BOOL);
            let func: SendSasFn = std::mem::transmute(sym);
            func(BOOL(0)); // FALSE = called from Session 0 SYSTEM service
        }
        let _ = FreeLibrary(lib);
    }
}

/// Locates `winlogon.exe` / interactive user token in `target_session` and launches
/// sibling `lumadesk-host.exe` (or `Strata.exe`) without ever corrupting user DPAPI configs.
fn ensure_host_running_in_session(target_session: u32) -> Result<()> {
    let exe = std::env::current_exe()?;
    let parent = exe.parent().ok_or_else(|| anyhow!("missing parent dir"))?;
    let host_exe = ["lumadesk-host.exe", "Strata.exe"]
        .into_iter()
        .map(|name| parent.join(name))
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("lumadesk-host.exe / Strata.exe not beside lumadesk-svc.exe"))?;

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut winlogon_pid: Option<u32> = None;
        let mut host_already_in_session = false;

        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase();
                let mut sid = 0u32;
                if ProcessIdToSessionId(entry.th32ProcessID, &mut sid).is_ok() && sid == target_session {
                    if name == "winlogon.exe" {
                        winlogon_pid = Some(entry.th32ProcessID);
                    } else if name == "lumadesk-host.exe" || name == "strata.exe" {
                        host_already_in_session = true;
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);

        if host_already_in_session {
            return Ok(());
        }

        // Prefer the active console user's own token (preserves user's %APPDATA%\Strata DPAPI keys);
        // only fall back to SYSTEM winlogon token on Pre-Login Lock Screen where SYSTEM uses isolated systemprofile.
        let mut raw_token = HANDLE::default();
        let token = if WTSQueryUserToken(target_session, &mut raw_token).is_ok() {
            raw_token
        } else {
            let pid = winlogon_pid
                .ok_or_else(|| anyhow!("winlogon.exe not found in session {target_session}"))?;
            let proc_h = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid)?;
            let mut wl_token = HANDLE::default();
            let tok_res = OpenProcessToken(proc_h, TOKEN_DUPLICATE | TOKEN_QUERY, &mut wl_token);
            let _ = CloseHandle(proc_h);
            tok_res?;
            wl_token
        };

        let mut dup_token = HANDLE::default();
        let dup_res = DuplicateTokenEx(
            token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut dup_token,
        );
        let _ = CloseHandle(token);
        dup_res?;

        let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
        let mut cmdline: Vec<u16> = format!("\"{}\"\0", host_exe.display())
            .encode_utf16()
            .collect();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let create_res = CreateProcessAsUserW(
            dup_token,
            None,
            PWSTR(cmdline.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE,
            None,
            None,
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup_token);
        if create_res.is_ok() {
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
            info!("Launched lumadesk-host.exe in session {target_session}");
            Ok(())
        } else {
            Err(anyhow!("CreateProcessAsUserW failed: {:?}", create_res))
        }
    }
}
