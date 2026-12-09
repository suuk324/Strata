//! Windows Remote ConPTY (`CreatePseudoConsole`) UTF-8 Interactive Terminal with automatic
//! piped fallback and Windows Job Object (`KILL_ON_JOB_CLOSE`) cleanup so disconnecting
//! ALWAYS terminates the spawned shell process tree cleanly (Stage 4 v2.7).

use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Result};
use lumadesk_proto::control::TerminalOpenMsg;
use tokio::sync::{watch, OwnedSemaphorePermit};
use tracing::warn;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, HANDLE, DUPLICATE_SAME_ACCESS, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, InitializeProcThreadAttributeList,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTUPINFOEXW, STARTUPINFOW, STARTF_USESTDHANDLES,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

enum TerminalBackend {
    ConPty {
        hpcon: isize,
        in_write: Arc<Mutex<Option<OwnedHandle>>>,
    },
    Piped {
        stdin: Arc<Mutex<Option<ChildStdin>>>,
        child: Mutex<Option<Child>>,
    },
}

pub struct RemoteTerminalSession {
    pub term_id: u32,
    backend: TerminalBackend,
    process: Arc<TerminalProcess>,
}

struct TerminalProcess {
    handle: OwnedHandle,
    job: Option<OwnedHandle>,
    terminating: AtomicBool,
}

impl TerminalProcess {
    fn new(handle: OwnedHandle) -> Self {
        let job = attach_job_object(HANDLE(handle.as_raw_handle()));
        Self { handle, job, terminating: AtomicBool::new(false) }
    }

    fn terminate(&self) {
        if self.terminating.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            if self.job.as_ref().is_some_and(|job| TerminateJobObject(HANDLE(job.as_raw_handle()), 0).is_ok()) {
                return;
            }
            let _ = TerminateProcess(HANDLE(self.handle.as_raw_handle()), 0);
        }
    }

    fn is_running(&self) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.handle.as_raw_handle()), 0) == WAIT_TIMEOUT }
    }
}

fn attach_job_object(proc_raw: HANDLE) -> Option<OwnedHandle> {
    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let owned = OwnedHandle::from_raw_handle(job.0);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ).ok()?;
        AssignProcessToJobObject(job, proc_raw).ok()?;
        Some(owned)
    }
}

impl RemoteTerminalSession {
    pub fn spawn<F>(
        term_id: u32,
        cols: u16,
        rows: u16,
        shell: Option<&str>,
        on_output: F,
    ) -> Result<Self>
    where
        F: Fn(u32, Vec<u8>) + Send + Sync + 'static,
    {
        let cb = Arc::new(on_output);
        match Self::spawn_conpty(term_id, cols, rows, shell, cb.clone()) {
            Ok(sess) => Ok(sess),
            Err(e) => {
                warn!("ConPTY unavailable ({e}), falling back to piped shell");
                Self::spawn_piped(term_id, shell, cb)
            }
        }
    }

    fn spawn_conpty<F>(
        term_id: u32,
        cols: u16,
        rows: u16,
        shell: Option<&str>,
        cb: Arc<F>,
    ) -> Result<Self>
    where
        F: Fn(u32, Vec<u8>) + Send + Sync + 'static,
    {
        unsafe {
            let mut in_read = HANDLE::default();
            let mut in_write = HANDLE::default();
            let mut out_read = HANDLE::default();
            let mut out_write = HANDLE::default();
            CreatePipe(&mut in_read, &mut in_write, None, 0)?;
            if let Err(e) = CreatePipe(&mut out_read, &mut out_write, None, 0) {
                let _ = CloseHandle(in_read);
                let _ = CloseHandle(in_write);
                return Err(e.into());
            }

            let size = COORD {
                X: cols.clamp(40, 320) as i16,
                Y: rows.clamp(12, 120) as i16,
            };
            let hpcon = match CreatePseudoConsole(size, in_read, out_write, 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = CloseHandle(in_read);
                    let _ = CloseHandle(in_write);
                    let _ = CloseHandle(out_read);
                    let _ = CloseHandle(out_write);
                    return Err(e.into());
                }
            };
            // ConPTY duplicates these ends; close originals immediately so pipe EOF propagates cleanly
            let _ = CloseHandle(in_read);
            let _ = CloseHandle(out_write);

            let mut attr_size: usize = 0;
            let _ = InitializeProcThreadAttributeList(
                LPPROC_THREAD_ATTRIBUTE_LIST(std::ptr::null_mut()),
                1,
                0,
                &mut attr_size,
            );
            if attr_size == 0 {
                ClosePseudoConsole(hpcon);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
                return Err(anyhow!("InitializeProcThreadAttributeList size=0"));
            }
            let mut attr_buf = vec![0u8; attr_size];
            let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());
            if let Err(e) = InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) {
                ClosePseudoConsole(hpcon);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
                return Err(e.into());
            }

            if let Err(e) = UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(hpcon.0 as *const c_void),
                std::mem::size_of::<HPCON>(),
                None,
                None,
            ) {
                DeleteProcThreadAttributeList(attr_list);
                ClosePseudoConsole(hpcon);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
                return Err(e.into());
            }

            let cmd_str = match shell {
                Some("cmd") => "cmd.exe /k chcp 65001 >nul",
                _ => "powershell.exe -NoLogo -NoProfile -NoExit -Command \"chcp 65001 >$null; [Console]::OutputEncoding=[System.Text.Encoding]::UTF8\"",
            };
            let mut cmdline: Vec<u16> = cmd_str.encode_utf16().chain(Some(0)).collect();

            let si = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW {
                    cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                    // Let ConPTY supply all three streams even if the host
                    // was itself launched from a console or redirected pipe.
                    dwFlags: STARTF_USESTDHANDLES,
                    hStdInput: INVALID_HANDLE_VALUE,
                    hStdOutput: INVALID_HANDLE_VALUE,
                    hStdError: INVALID_HANDLE_VALUE,
                    ..Default::default()
                },
                lpAttributeList: attr_list,
            };
            let mut pi = PROCESS_INFORMATION::default();
            let create_res = CreateProcessW(
                None,
                PWSTR(cmdline.as_mut_ptr()),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT,
                None,
                None,
                &si.StartupInfo,
                &mut pi,
            );
            DeleteProcThreadAttributeList(attr_list);

            if let Err(e) = create_res {
                ClosePseudoConsole(hpcon);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
                return Err(e.into());
            }
            let _ = CloseHandle(pi.hThread);
            let process = Arc::new(TerminalProcess::new(OwnedHandle::from_raw_handle(pi.hProcess.0)));

            // Spawn ConPTY output reader (UTF-8 stream including VT sequences)
            let out_file_owned = OwnedHandle::from_raw_handle(out_read.0 as _);
            let _ = thread::Builder::new()
                .name(format!("strata-conpty-out-{term_id}"))
                .spawn(move || {
                    let mut f = std::fs::File::from(out_file_owned);
                    read_utf8_output(&mut f, |bytes| cb(term_id, bytes));
                });

            let in_owned = OwnedHandle::from_raw_handle(in_write.0 as _);
            Ok(Self {
                term_id,
                backend: TerminalBackend::ConPty {
                    hpcon: hpcon.0 as isize,
                    in_write: Arc::new(Mutex::new(Some(in_owned))),
                },
                process,
            })
        }
    }

    fn spawn_piped<F>(term_id: u32, shell: Option<&str>, cb: Arc<F>) -> Result<Self>
    where
        F: Fn(u32, Vec<u8>) + Send + Sync + 'static,
    {
        let exe = match shell {
            Some("cmd") => "cmd.exe",
            _ => "powershell.exe",
        };
        let mut cmd = Command::new(exe);
        if exe == "powershell.exe" {
            cmd.args(["-NoLogo", "-NoProfile"]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;

        let process = unsafe {
            let own_process = GetCurrentProcess();
            let mut duplicate = HANDLE::default();
            if let Err(error) = DuplicateHandle(
                own_process, HANDLE(child.as_raw_handle()), own_process, &mut duplicate,
                0, false, DUPLICATE_SAME_ACCESS,
            ) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
            Arc::new(TerminalProcess::new(OwnedHandle::from_raw_handle(duplicate.0)))
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Some(mut out) = stdout {
            let cb_c = cb.clone();
            let _ = thread::Builder::new()
                .name(format!("lumadesk-term-out-{term_id}"))
                .spawn(move || {
                    read_utf8_output(&mut out, |bytes| cb_c(term_id, bytes));
                });
        }
        if let Some(mut err) = stderr {
            let cb_c = cb;
            let _ = thread::Builder::new()
                .name(format!("lumadesk-term-err-{term_id}"))
                .spawn(move || {
                    read_utf8_output(&mut err, |bytes| cb_c(term_id, bytes));
                });
        }

        Ok(Self {
            term_id,
            backend: TerminalBackend::Piped {
                stdin: Arc::new(Mutex::new(stdin)),
                child: Mutex::new(Some(child)),
            },
            process,
        })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        if let TerminalBackend::ConPty { hpcon, .. } = &self.backend {
            unsafe {
                ResizePseudoConsole(
                    HPCON(*hpcon),
                    COORD {
                        X: cols.clamp(40, 320) as i16,
                        Y: rows.clamp(12, 120) as i16,
                    },
                )?;
            }
        }
        Ok(())
    }

    pub fn write_input(&self, bytes: &[u8]) -> Result<()> {
        match &self.backend {
            TerminalBackend::ConPty { in_write, .. } => {
                let g = in_write.lock().unwrap();
                let Some(ref h) = *g else {
                    return Err(anyhow!("ConPTY stdin closed"));
                };
                unsafe {
                    let mut written = 0u32;
                    WriteFile(
                        HANDLE(h.as_raw_handle() as *mut c_void),
                        Some(bytes),
                        Some(&mut written),
                        None,
                    )?;
                }
                Ok(())
            }
            TerminalBackend::Piped { stdin, .. } => {
                let mut g = stdin.lock().unwrap();
                let Some(ref mut s) = *g else {
                    return Err(anyhow!("terminal stdin closed"));
                };
                s.write_all(bytes)?;
                s.flush()?;
                Ok(())
            }
        }
    }

    pub fn close(&mut self) {
        self.process.terminate();
        match &mut self.backend {
            TerminalBackend::ConPty {
                hpcon,
                in_write,
            } => {
                *in_write.lock().unwrap() = None;
                let hpcon = std::mem::take(hpcon);
                unsafe {
                    if hpcon != 0 {
                        ClosePseudoConsole(HPCON(hpcon));
                    }
                }
            }
            TerminalBackend::Piped { stdin, child } => {
                *stdin.lock().unwrap() = None;
                if let Some(mut ch) = child.lock().unwrap().take() {
                    let _ = ch.kill();
                    let _ = ch.wait();
                }
            }
        }
    }
}

fn read_utf8_output(reader: &mut impl Read, mut emit: impl FnMut(Vec<u8>)) {
    let mut buf = [0u8; 4096];
    let mut carry = 0;
    while let Ok(n) = reader.read(&mut buf[carry..]) {
        if n == 0 {
            break;
        }
        let len = carry + n;
        let mut checked = 0;
        while let Err(error) = std::str::from_utf8(&buf[checked..len]) {
            checked += error.valid_up_to();
            let Some(invalid_len) = error.error_len() else { break; };
            checked += invalid_len;
        }
        let end = if std::str::from_utf8(&buf[checked..len]).is_ok() { len } else { checked };
        if end > 0 {
            emit(buf[..end].to_vec());
        }
        buf.copy_within(end..len, 0);
        carry = len - end;
    }
    if carry > 0 {
        emit(buf[..carry].to_vec());
    }
}

impl Drop for RemoteTerminalSession {
    fn drop(&mut self) {
        self.close();
    }
}

pub enum TerminalCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
}

pub enum TerminalEvent {
    Ready,
    Failed,
    Output(Vec<u8>),
    Closed,
}

#[derive(Default)]
struct TerminalCancellation {
    cancelled: AtomicBool,
    process: Mutex<Option<Arc<TerminalProcess>>>,
}

pub struct TerminalWorker {
    pub epoch: u64,
    commands: mpsc::SyncSender<TerminalCommand>,
    cancellation: Arc<TerminalCancellation>,
    thread: Option<thread::JoinHandle<()>>,
    pub completion: watch::Receiver<()>,
}

impl TerminalWorker {
    pub fn start(
        request: TerminalOpenMsg,
        epoch: u64,
        permit: OwnedSemaphorePermit,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
        event: impl Fn(TerminalEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let (commands, incoming) = mpsc::sync_channel(16);
        let (finished, completion) = watch::channel(());
        let cancellation = Arc::new(TerminalCancellation::default());
        let worker_cancellation = cancellation.clone();
        let can_run = Arc::new(move || !worker_cancellation.cancelled.load(Ordering::Acquire) && allowed());
        let event = Arc::new(event);
        let thread = thread::Builder::new().name("strata-terminal".into()).spawn({
            let cancellation = cancellation.clone();
            move || {
                let _permit = permit;
                let _finished = finished;
                if !can_run() { return; }
                let send_output = {
                    let can_run = can_run.clone();
                    let event = event.clone();
                    move |_, bytes| {
                        if can_run() { event(TerminalEvent::Output(bytes)); }
                    }
                };
                let mut terminal = match RemoteTerminalSession::spawn(
                    request.term_id, request.cols, request.rows, request.shell.as_deref(), send_output,
                ) {
                    Ok(terminal) => terminal,
                    Err(error) => {
                        warn!("Unable to open remote terminal: {error:#}");
                        if can_run() { event(TerminalEvent::Failed); }
                        return;
                    }
                };
                {
                    let mut process = cancellation.process.lock().unwrap();
                    if !can_run() { return; }
                    *process = Some(terminal.process.clone());
                }
                if can_run() { event(TerminalEvent::Ready); }
                while can_run() && terminal.process.is_running() {
                    let command = match incoming.recv_timeout(Duration::from_millis(100)) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if !can_run() { break; }
                    let result = match command {
                        TerminalCommand::Write(bytes) => terminal.write_input(&bytes),
                        TerminalCommand::Resize(cols, rows) => terminal.resize(cols, rows),
                    };
                    if let Err(error) = result {
                        warn!("Remote terminal I/O stopped: {error:#}");
                        break;
                    }
                }
                terminal.close();
                cancellation.process.lock().unwrap().take();
                if can_run() { event(TerminalEvent::Closed); }
            }
        })?;
        Ok(Self { epoch, commands, cancellation, thread: Some(thread), completion })
    }

    pub fn submit(&self, command: TerminalCommand) -> bool {
        self.commands.try_send(command).is_ok()
    }
}

impl Drop for TerminalWorker {
    fn drop(&mut self) {
        self.cancellation.cancelled.store(true, Ordering::Release);
        let process = self.cancellation.process.lock().unwrap().take();
        if let (Some(process), Some(thread)) = (process, self.thread.take()) {
            // Terminate the spawned job independently of a blocked pipe call.
            let _ = thread::Builder::new().name("strata-terminal-cleanup".into()).spawn(move || {
                process.terminate();
                unsafe { let _ = CancelSynchronousIo(HANDLE(thread.as_raw_handle())); }
            });
        }
    }
}
