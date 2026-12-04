//! Windows Remote ConPTY (`CreatePseudoConsole`) UTF-8 Interactive Terminal with automatic
//! piped fallback and Windows Job Object (`KILL_ON_JOB_CLOSE`) cleanup so disconnecting
//! ALWAYS terminates the spawned shell process tree cleanly (Stage 4 v2.7).

use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{anyhow, Result};
use tracing::warn;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
    TerminateProcess, UpdateProcThreadAttribute, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTUPINFOEXW, STARTUPINFOW,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

enum TerminalBackend {
    ConPty {
        hpcon: isize,
        in_write: Arc<Mutex<Option<OwnedHandle>>>,
        process_handle: isize,
    },
    Piped {
        stdin: Arc<Mutex<Option<ChildStdin>>>,
        child: Mutex<Option<Child>>,
    },
}

pub struct RemoteTerminalSession {
    pub term_id: u32,
    backend: TerminalBackend,
    job_handle: Option<isize>,
}

fn attach_job_object(proc_raw: HANDLE) -> Option<isize> {
    unsafe {
        CreateJobObjectW(None, None).ok().map(|job| {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            let _ = AssignProcessToJobObject(job, proc_raw);
            job.0 as isize
        })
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
            let job_handle = attach_job_object(pi.hProcess);

            // Spawn ConPTY output reader (UTF-8 stream including VT sequences)
            let out_file_owned = OwnedHandle::from_raw_handle(out_read.0 as _);
            let _ = thread::Builder::new()
                .name(format!("strata-conpty-out-{term_id}"))
                .spawn(move || {
                    let mut f = std::fs::File::from(out_file_owned);
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = f.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        cb(term_id, buf[..n].to_vec());
                    }
                });

            let in_owned = OwnedHandle::from_raw_handle(in_write.0 as _);
            Ok(Self {
                term_id,
                backend: TerminalBackend::ConPty {
                    hpcon: hpcon.0 as isize,
                    in_write: Arc::new(Mutex::new(Some(in_owned))),
                    process_handle: pi.hProcess.0 as isize,
                },
                job_handle,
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

        let job_handle = attach_job_object(HANDLE(child.as_raw_handle() as *mut c_void));

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Some(mut out) = stdout {
            let cb_c = cb.clone();
            let _ = thread::Builder::new()
                .name(format!("lumadesk-term-out-{term_id}"))
                .spawn(move || {
                    let mut buf = [0u8; 2048];
                    while let Ok(n) = out.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        cb_c(term_id, buf[..n].to_vec());
                    }
                });
        }
        if let Some(mut err) = stderr {
            let cb_c = cb;
            let _ = thread::Builder::new()
                .name(format!("lumadesk-term-err-{term_id}"))
                .spawn(move || {
                    let mut buf = [0u8; 2048];
                    while let Ok(n) = err.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        cb_c(term_id, buf[..n].to_vec());
                    }
                });
        }

        Ok(Self {
            term_id,
            backend: TerminalBackend::Piped {
                stdin: Arc::new(Mutex::new(stdin)),
                child: Mutex::new(Some(child)),
            },
            job_handle,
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
        match &self.backend {
            TerminalBackend::ConPty {
                hpcon,
                in_write,
                process_handle,
            } => {
                *in_write.lock().unwrap() = None;
                unsafe {
                    if *hpcon != 0 {
                        ClosePseudoConsole(HPCON(*hpcon));
                    }
                    if *process_handle != 0 {
                        let ph = HANDLE(*process_handle as *mut c_void);
                        let _ = TerminateProcess(ph, 0);
                        let _ = CloseHandle(ph);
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
        if let Some(raw) = self.job_handle.take() {
            unsafe {
                let _ = CloseHandle(HANDLE(raw as *mut c_void));
            }
        }
    }
}

impl Drop for RemoteTerminalSession {
    fn drop(&mut self) {
        self.close();
    }
}
