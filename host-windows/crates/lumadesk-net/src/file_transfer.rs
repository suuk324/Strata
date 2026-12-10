//! Single-UDP ARQ Stream 1 Resumable Bidirectional File Transfer Engine (V5 M6).
//! - Lists Windows drives (`""`) and directory trees cleanly.
//! - Uploads write to a private staging file and publish after size and SHA-256 validation.
//! - Strictly sanitizes filenames to eliminate `..` path traversal risks.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, ensure, Context, Result};
use base64::Engine as _;
use lumadesk_proto::control::{
    encode_control_payload, ControlMsgType, FileChunkMsg, FileCompleteMsg, FileDownloadReq,
    FileEntryInfo, FileListResp, FileUploadInit,
};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use uuid::Uuid;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};

const FILE_CHUNK_SIZE: usize = 64 * 1024;

pub fn list_directory(path: &str) -> FileListResp {
    if path.trim().is_empty() {
        let mut drives = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if Path::new(&root).exists() {
                drives.push(FileEntryInfo {
                    name: format!("本地磁盘 ({}:)", letter as char),
                    path: root,
                    is_dir: true,
                    size: 0,
                    modified_unix: 0,
                });
            }
        }
        return FileListResp {
            path: String::new(),
            entries: drives,
            error: None,
        };
    }

    let dir = Path::new(path);
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            let mut entries = Vec::new();
            let mut response_bytes = path.len().saturating_mul(6) + 1024;
            for item in rd.flatten() {
                let meta = match item.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                let name = item.file_name().to_string_lossy().to_string();
                let full_path = item.path().to_string_lossy().to_string();
                let modified_unix = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let entry = FileEntryInfo {
                    name,
                    path: full_path,
                    is_dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    modified_unix,
                };
                response_bytes += serde_json::to_vec(&entry).map_or(256 * 1024, |json| json.len() + 1);
                if response_bytes > 256 * 1024 {
                    return FileListResp {
                        path: path.to_string(),
                        entries: Vec::new(),
                        error: Some("目录内容超过传输上限，请选择较小的子目录".into()),
                    };
                }
                entries.push(entry);
            }
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            FileListResp {
                path: path.to_string(),
                entries,
                error: None,
            }
        }
        Err(e) => FileListResp {
            path: path.to_string(),
            entries: Vec::new(),
            error: Some(format!("无法读取目录: {e}")),
        },
    }
}

/// Sanitizes an incoming filename so it can never escape the target save directory.
pub fn sanitize_filename(name: &str) -> Result<String> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.trim().is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    {
        return Err(anyhow!("unsafe filename rejected"));
    }
    Ok(name.to_owned())
}

struct ActiveUpload {
    part_path: PathBuf,
    final_path: PathBuf,
    safe_name: String,
    file: Option<File>,
    total_size: u64,
    received: u64,
    hasher: Sha256,
}

fn disambiguate_available_path(dir: &Path, safe_name: &str) -> Result<PathBuf> {
    let initial = dir.join(safe_name);
    if !initial.try_exists()? {
        return Ok(initial);
    }
    let path_name = Path::new(safe_name);
    let stem = path_name
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(safe_name);
    let ext = path_name.extension().and_then(|e| e.to_str());
    for idx in 1..=9999 {
        let candidate_name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({idx}).{ext}"),
            _ => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    Err(anyhow!("目标目录同名文件过多"))
}

impl Drop for ActiveUpload {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.part_path);
    }
}

pub fn file_failure(transfer_id: String, error: String) -> FileCompleteMsg {
    FileCompleteMsg {
        transfer_id,
        total_size: 0,
        sha256_hex: String::new(),
        ok: false,
        error: Some(error),
    }
}

pub struct ActiveDownload {
    pub transfer_id: String,
    messages: mpsc::Receiver<Vec<u8>>,
}

impl ActiveDownload {
    pub fn start(req: FileDownloadReq) -> Self {
        let (tx, messages) = mpsc::channel(2);
        let transfer_id = req.transfer_id.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = Self::send_file(&req, &tx) {
                let failure = file_failure(req.transfer_id, format!("下载失败: {e}"));
                if let Ok(payload) = encode_control_payload(ControlMsgType::FileComplete, &failure)
                {
                    let _ = tx.blocking_send(payload);
                }
            }
        });
        Self {
            transfer_id,
            messages,
        }
    }

    pub fn next_message(&mut self) -> Result<Option<Vec<u8>>, mpsc::error::TryRecvError> {
        match self.messages.try_recv() {
            Ok(message) => Ok(Some(message)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn send_file(req: &FileDownloadReq, tx: &mpsc::Sender<Vec<u8>>) -> Result<()> {
        let mut file = File::open(&req.remote_path)?;
        let metadata = file.metadata()?;
        let total_size = metadata.len();
        if !metadata.is_file() || req.offset > total_size {
            return Err(anyhow!("文件不可下载或续传偏移超出文件大小"));
        }
        let mut offset = 0u64;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; FILE_CHUNK_SIZE];
        while offset < total_size && !tx.is_closed() {
            let boundary = if offset < req.offset {
                req.offset
            } else {
                total_size
            };
            let count = (boundary - offset).min(FILE_CHUNK_SIZE as u64) as usize;
            let bytes = &mut buffer[..count];
            file.read_exact(bytes)?;
            hasher.update(&*bytes);
            if offset >= req.offset {
                let chunk = FileChunkMsg {
                    transfer_id: req.transfer_id.clone(),
                    offset,
                    data_b64: base64::engine::general_purpose::STANDARD.encode(&*bytes),
                };
                tx.blocking_send(encode_control_payload(ControlMsgType::FileChunk, &chunk)?)?;
            }
            offset += count as u64;
        }
        if !tx.is_closed() {
            let current = file.metadata()?;
            if current.len() != total_size || current.modified()? != metadata.modified()? {
                return Err(anyhow!("源文件在下载过程中发生变化"));
            }
            let done = FileCompleteMsg {
                transfer_id: req.transfer_id.clone(),
                total_size,
                sha256_hex: hex::encode(hasher.finalize()),
                ok: true,
                error: None,
            };
            tx.blocking_send(encode_control_payload(ControlMsgType::FileComplete, &done)?)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct FileTransferManager {
    uploads: HashMap<String, ActiveUpload>,
}

impl FileTransferManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn init_upload(&mut self, init: &FileUploadInit, default_dir: &str) -> Result<()> {
        let safe_name = sanitize_filename(&init.file_name)?;
        ensure!(!default_dir.is_empty(), "未配置上传目录");
        std::fs::create_dir_all(default_dir)?;
        let root = std::fs::canonicalize(default_dir)?;
        let dir = if let Some(target) = init.target_dir.as_deref() {
            let path = Path::new(target);
            ensure!(path.is_absolute() && !path.components().any(|part| matches!(part, Component::ParentDir)),
                "上传目录必须是文件保存目录下的绝对路径");
            let dir = path.canonicalize()?;
            ensure!(dir.starts_with(&root) && dir.is_dir(), "上传目录不在配置的文件保存目录下");
            dir
        } else {
            root
        };
        if let Some(current) = self.uploads.get(&init.transfer_id) {
            if current.safe_name == safe_name
                && current.final_path.parent() == Some(dir.as_path())
                && current.total_size == init.total_size
                && current.received == init.offset
            {
                return Ok(());
            }
            return Err(anyhow!("上传会话与续传偏移不匹配"));
        }
        if init.offset != 0 {
            return Err(anyhow!("上传续传会话不存在"));
        }
        if !self.uploads.is_empty() {
            return Err(anyhow!("已有上传任务进行中"));
        }
        let final_path = disambiguate_available_path(&dir, &safe_name)?;
        let part_path = dir.join(format!(".strata-{}.part", Uuid::new_v4()));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&part_path)?;

        self.uploads.insert(
            init.transfer_id.clone(),
            ActiveUpload {
                part_path,
                final_path,
                safe_name,
                file: Some(file),
                total_size: init.total_size,
                received: 0,
                hasher: Sha256::new(),
            },
        );
        Ok(())
    }

    pub fn write_upload_chunk(&mut self, chunk: &FileChunkMsg) -> Result<()> {
        let up = self
            .uploads
            .get_mut(&chunk.transfer_id)
            .ok_or_else(|| anyhow!("unknown upload transfer_id"))?;
        if chunk.data_b64.len() > FILE_CHUNK_SIZE.div_ceil(3) * 4 {
            return Err(anyhow!("文件分块过大"));
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(&chunk.data_b64)?;
        if chunk.offset != up.received
            || bytes.is_empty()
            || bytes.len() > FILE_CHUNK_SIZE
            || bytes.len() as u64 > up.total_size - up.received
        {
            return Err(anyhow!("文件分块偏移或长度无效"));
        }
        up.file
            .as_mut()
            .expect("active upload file")
            .write_all(&bytes)?;
        up.hasher.update(&bytes);
        up.received += bytes.len() as u64;
        Ok(())
    }

    pub fn cancel_upload(&mut self, id: &str) {
        self.uploads.remove(id);
    }

    pub fn has_upload(&self, id: &str) -> bool {
        self.uploads.contains_key(id)
    }

    pub fn finalize_upload(&mut self, msg: &FileCompleteMsg) -> FileCompleteMsg {
        let mut finish = || -> Result<FileCompleteMsg> {
            let mut up = self
                .uploads
                .remove(&msg.transfer_id)
                .context("传输会话不存在")?;
            if !msg.ok || up.received != up.total_size || msg.total_size != up.total_size {
                return Err(anyhow!("上传已取消或文件大小校验失败"));
            }
            let actual_sha = hex::encode(up.hasher.clone().finalize());
            if !actual_sha.eq_ignore_ascii_case(&msg.sha256_hex) {
                return Err(anyhow!("SHA-256 校验失败"));
            }
            let file = up.file.take().expect("active upload file");
            file.sync_all()?;
            drop(file);
            // Move on the same volume in one operation, with Windows' no-replace semantics.
            let src: Vec<u16> = up.part_path.as_os_str().encode_wide().chain([0]).collect();
            let dst: Vec<u16> = up.final_path.as_os_str().encode_wide().chain([0]).collect();
            unsafe {
                MoveFileExW(
                    PCWSTR(src.as_ptr()),
                    PCWSTR(dst.as_ptr()),
                    MOVE_FILE_FLAGS(0),
                )
            }
            .context("发布文件失败，目标可能已有同名文件")?;
            Ok(FileCompleteMsg {
                transfer_id: msg.transfer_id.clone(),
                total_size: up.received,
                sha256_hex: actual_sha,
                ok: true,
                error: None,
            })
        };
        finish().unwrap_or_else(|err| file_failure(msg.transfer_id.clone(), err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_list_upload_sha256_atomic_rename_and_traversal_block() {
        // Traversal must be rejected
        assert!(sanitize_filename("..\\..\\evil.exe").is_err());
        assert!(sanitize_filename("foo/bar.txt").is_err());
        assert_eq!(
            sanitize_filename("report_2026.pdf").unwrap(),
            "report_2026.pdf"
        );

        // Drive listing works on Windows
        let drives = list_directory("");
        assert!(!drives.entries.is_empty());

        // Upload -> .part -> SHA-256 verify -> atomic rename
        let tmp_dir = std::env::temp_dir().join(format!("lumadesk_ft_{}", std::process::id()));
        let mut mgr = FileTransferManager::new();
        let data = b"LumaDesk V5 resumable file transfer SHA-256 test payload!";
        let expected_sha = hex::encode(Sha256::digest(data));

        mgr.init_upload(
            &FileUploadInit {
                transfer_id: "tx-1".into(),
                file_name: "hello.txt".into(),
                target_dir: Some(tmp_dir.to_string_lossy().to_string()),
                total_size: data.len() as u64,
                offset: 0,
            },
            &tmp_dir.to_string_lossy(),
        )
        .unwrap();
        mgr.write_upload_chunk(&FileChunkMsg {
            transfer_id: "tx-1".into(),
            offset: 0,
            data_b64: base64::engine::general_purpose::STANDARD.encode(data),
        })
        .unwrap();
        let res = mgr.finalize_upload(&FileCompleteMsg {
            transfer_id: "tx-1".into(),
            total_size: data.len() as u64,
            sha256_hex: expected_sha.clone(),
            ok: true,
            error: None,
        });
        assert!(res.ok, "upload failed: {:?}", res.error);
        assert_eq!(res.sha256_hex, expected_sha);
        assert_eq!(std::fs::read(tmp_dir.join("hello.txt")).unwrap(), data);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn rejects_bad_hash_and_preserves_a_destination_created_during_upload() {
        let directory = std::env::temp_dir().join(format!("strata-upload-{}", Uuid::new_v4()));
        let mut manager = FileTransferManager::new();
        let mut init = FileUploadInit {
            transfer_id: "staged".into(),
            file_name: "report.txt".into(),
            target_dir: Some(directory.to_string_lossy().into_owned()),
            total_size: 1,
            offset: 0,
        };
        let mut chunk = FileChunkMsg {
            transfer_id: init.transfer_id.clone(),
            offset: 0,
            data_b64: base64::engine::general_purpose::STANDARD.encode(b"a"),
        };
        manager.init_upload(&init, &directory.to_string_lossy()).unwrap();
        manager.write_upload_chunk(&chunk).unwrap();
        let mut done = FileCompleteMsg {
            transfer_id: init.transfer_id.clone(),
            total_size: 1,
            sha256_hex: String::new(),
            ok: true,
            error: None,
        };
        assert!(!manager.finalize_upload(&done).ok);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);

        manager.init_upload(&init, &directory.to_string_lossy()).unwrap();
        manager.write_upload_chunk(&chunk).unwrap();
        init.offset = 1;
        manager.init_upload(&init, &directory.to_string_lossy()).unwrap();
        chunk.offset = 1;
        assert!(manager.write_upload_chunk(&chunk).is_err());
        done.sha256_hex = hex::encode(Sha256::digest(b"a"));
        let destination = directory.join(&init.file_name);
        std::fs::write(&destination, b"existing").unwrap();
        assert!(!manager.finalize_upload(&done).ok);
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        assert!(sanitize_filename("NUL.txt").is_err());
        assert!(sanitize_filename("report.txt.").is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn auto_disambiguates_duplicate_upload_filenames() {
        let dir = std::env::temp_dir().join(format!("strata-dup-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("photo.png"), b"first").unwrap();
        std::fs::write(dir.join("photo (1).png"), b"second").unwrap();

        let mut manager = FileTransferManager::new();
        let data = b"third";
        let expected_sha = hex::encode(Sha256::digest(data));
        let dir_str = dir.to_string_lossy().into_owned();
        manager
            .init_upload(
                &FileUploadInit {
                    transfer_id: "dup-1".into(),
                    file_name: "photo.png".into(),
                    target_dir: None,
                    total_size: data.len() as u64,
                    offset: 0,
                },
                &dir_str,
            )
            .unwrap();
        manager
            .write_upload_chunk(&FileChunkMsg {
                transfer_id: "dup-1".into(),
                offset: 0,
                data_b64: base64::engine::general_purpose::STANDARD.encode(data),
            })
            .unwrap();
        let done = manager.finalize_upload(&FileCompleteMsg {
            transfer_id: "dup-1".into(),
            total_size: data.len() as u64,
            sha256_hex: expected_sha,
            ok: true,
            error: None,
        });
        assert!(done.ok, "duplicate rename upload failed: {:?}", done.error);
        assert_eq!(std::fs::read(dir.join("photo.png")).unwrap(), b"first");
        assert_eq!(std::fs::read(dir.join("photo (1).png")).unwrap(), b"second");
        assert_eq!(std::fs::read(dir.join("photo (2).png")).unwrap(), b"third");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
