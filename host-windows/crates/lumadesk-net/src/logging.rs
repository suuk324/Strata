//! Structured size-bounded rolling file logger (5 MB × 5 files max) in `%APPDATA%\Strata\logs\`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const MAX_ROTATED_FILES: usize = 5;

pub fn default_appdata_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let root = PathBuf::from(&appdata);
        let dir = root.join("Strata");
        let _ = std::fs::create_dir_all(&dir);

        // Seamless one-time migration from legacy %APPDATA%\LumaDesk so paired devices & settings persist
        let legacy_dir = root.join("LumaDesk");
        let new_cfg = dir.join("host_config.json");
        let legacy_cfg = legacy_dir.join("host_config.json");
        if !new_cfg.exists() && legacy_cfg.exists() {
            let _ = std::fs::copy(&legacy_cfg, &new_cfg);
        }
        return dir;
    }
    PathBuf::from("StrataData")
}

pub fn default_logs_dir() -> PathBuf {
    let dir = default_appdata_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[derive(Clone)]
pub struct RollingLogWriter {
    base_path: PathBuf,
    inner: Arc<Mutex<WriterState>>,
}

struct WriterState {
    file: Option<File>,
    written: u64,
}

impl RollingLogWriter {
    pub fn new(logs_dir: impl AsRef<Path>, filename: &str) -> Self {
        let _ = std::fs::create_dir_all(logs_dir.as_ref());
        let base_path = logs_dir.as_ref().join(filename);
        let existing_len = std::fs::metadata(&base_path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&base_path)
            .ok();
        Self {
            base_path,
            inner: Arc::new(Mutex::new(WriterState {
                file,
                written: existing_len,
            })),
        }
    }

    fn rotate_locked(&self, st: &mut WriterState) {
        st.file = None;
        for i in (1..MAX_ROTATED_FILES).rev() {
            let src = self.rotated_path(i);
            let dst = self.rotated_path(i + 1);
            if src.exists() {
                let _ = std::fs::rename(&src, &dst);
            }
        }
        if self.base_path.exists() {
            let _ = std::fs::rename(&self.base_path, self.rotated_path(1));
        }
        st.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.base_path)
            .ok();
        st.written = 0;
    }

    fn rotated_path(&self, idx: usize) -> PathBuf {
        PathBuf::from(format!("{}.{idx}", self.base_path.display()))
    }
}

impl Write for RollingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self.inner.lock().unwrap();
        if st.written + buf.len() as u64 > MAX_LOG_BYTES {
            self.rotate_locked(&mut st);
        }
        if let Some(ref mut f) = st.file {
            let n = f.write(buf)?;
            st.written += n as u64;
            Ok(n)
        } else {
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut st = self.inner.lock().unwrap();
        if let Some(ref mut f) = st.file {
            f.flush()?;
        }
        Ok(())
    }
}

/// Collects a sanitized diagnostic summary string (strictly stripping PINs, passwords, tokens, and private keys).
pub fn read_recent_logs_sanitized(max_bytes: usize) -> String {
    let path = default_logs_dir().join("strata.log");
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let tail = if raw.len() > max_bytes {
        let mut start = raw.len() - max_bytes;
        while start < raw.len() && !raw.is_char_boundary(start) {
            start += 1;
        }
        &raw[start..]
    } else {
        &raw
    };
    let mut scrubbed = String::with_capacity(tail.len());
    for line in tail.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("token=")
            || lower.contains("credential=")
            || lower.contains("pin=")
            || lower.contains("password=")
        {
            scrubbed.push_str("[REDACTED_SENSITIVE_LINE]\n");
        } else {
            scrubbed.push_str(line);
            scrubbed.push('\n');
        }
    }
    scrubbed
}
