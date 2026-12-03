//! Windows Remote PowerShell/CMD Terminal backed by a Windows Job Object (`KILL_ON_JOB_CLOSE`)
//! so disconnecting a session ALWAYS terminates the entire spawned process tree cleanly (V5 M6).

use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{anyhow, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct RemoteTerminalSession {
    pub term_id: u32,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Mutex<Option<Child>>,
    job_handle: Option<isize>,
}

impl RemoteTerminalSession {
    pub fn spawn<F>(term_id: u32, shell: Option<&str>, on_output: F) -> Result<Self>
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

        // Bind child to a Windows Job Object with KILL_ON_JOB_CLOSE so no orphan shells ever survive!
        let job_handle = unsafe {
            CreateJobObjectW(None, None).ok().map(|job| {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let proc_h = HANDLE(child.as_raw_handle() as *mut core::ffi::c_void);
                let _ = AssignProcessToJobObject(job, proc_h);
                job.0 as isize
            })
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let cb = Arc::new(on_output);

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
            stdin: Arc::new(Mutex::new(stdin)),
            child: Mutex::new(Some(child)),
            job_handle,
        })
    }

    pub fn write_input(&self, bytes: &[u8]) -> Result<()> {
        let mut g = self.stdin.lock().unwrap();
        let Some(ref mut stdin) = *g else {
            return Err(anyhow!("terminal stdin closed"));
        };
        stdin.write_all(bytes)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn close(&mut self) {
        *self.stdin.lock().unwrap() = None;
        if let Some(mut ch) = self.child.lock().unwrap().take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        if let Some(raw) = self.job_handle.take() {
            unsafe {
                let _ = CloseHandle(HANDLE(raw as *mut core::ffi::c_void));
            }
        }
    }
}

impl Drop for RemoteTerminalSession {
    fn drop(&mut self) {
        self.close();
    }
}
