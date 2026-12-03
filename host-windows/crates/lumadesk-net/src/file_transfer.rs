//! Single-UDP ARQ Stream 1 Resumable Bidirectional File Transfer Engine (V5 M6).
//! - Lists Windows drives (`""`) and directory trees cleanly.
//! - Uploads write atomically to `<name>.part`, verify SHA-256, then atomically rename to final path.
//! - Strictly sanitizes filenames to eliminate `..` path traversal risks.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, Result};
use base64::Engine as _;
use lumadesk_proto::control::{
    FileChunkMsg, FileCompleteMsg, FileDownloadReq, FileEntryInfo, FileListResp, FileUploadInit,
};
use sha2::{Digest, Sha256};

const DOWNLOAD_CHUNK_SIZE: usize = 64 * 1024;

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
                entries.push(FileEntryInfo {
                    name,
                    path: full_path,
                    is_dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    modified_unix,
                });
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
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
    {
        return Err(anyhow!("unsafe filename rejected"));
    }
    Ok(trimmed.to_string())
}

struct ActiveUpload {
    part_path: PathBuf,
    final_path: PathBuf,
    file: File,
    total_size: u64,
    received: u64,
}

#[derive(Default)]
pub struct FileTransferManager {
    uploads: HashMap<String, ActiveUpload>,
}

impl FileTransferManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads a file from `req.offset` into chunk messages + final SHA-256 completion message.
    pub fn prepare_download(req: &FileDownloadReq) -> Result<(Vec<FileChunkMsg>, FileCompleteMsg)> {
        let mut f = File::open(&req.remote_path)?;
        let total_size = f.metadata()?.len();
        let mut hasher = Sha256::new();
        {
            let mut full_buf = vec![0u8; DOWNLOAD_CHUNK_SIZE];
            loop {
                let n = f.read(&mut full_buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&full_buf[..n]);
            }
        }
        let sha256_hex = hex::encode(hasher.finalize());

        f.seek(SeekFrom::Start(req.offset.min(total_size)))?;
        let mut chunks = Vec::new();
        let mut offset = req.offset.min(total_size);
        let mut buf = vec![0u8; DOWNLOAD_CHUNK_SIZE];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            chunks.push(FileChunkMsg {
                transfer_id: req.transfer_id.clone(),
                offset,
                data_b64: base64::engine::general_purpose::STANDARD.encode(&buf[..n]),
            });
            offset += n as u64;
        }

        let done = FileCompleteMsg {
            transfer_id: req.transfer_id.clone(),
            total_size,
            sha256_hex,
            ok: true,
            error: None,
        };
        Ok((chunks, done))
    }

    pub fn init_upload(&mut self, init: &FileUploadInit, default_dir: &str) -> Result<()> {
        let safe_name = sanitize_filename(&init.file_name)?;
        let dir = PathBuf::from(init.target_dir.as_deref().unwrap_or(default_dir));
        std::fs::create_dir_all(&dir)?;

        let final_path = dir.join(&safe_name);
        let part_path = dir.join(format!("{safe_name}.part"));
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .open(&part_path)?;
        file.seek(SeekFrom::Start(init.offset))?;

        self.uploads.insert(
            init.transfer_id.clone(),
            ActiveUpload {
                part_path,
                final_path,
                file,
                total_size: init.total_size,
                received: init.offset,
            },
        );
        Ok(())
    }

    pub fn write_upload_chunk(&mut self, chunk: &FileChunkMsg) -> Result<()> {
        let up = self
            .uploads
            .get_mut(&chunk.transfer_id)
            .ok_or_else(|| anyhow!("unknown upload transfer_id"))?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(&chunk.data_b64)?;
        up.file.seek(SeekFrom::Start(chunk.offset))?;
        up.file.write_all(&bytes)?;
        up.received = up.received.max(chunk.offset + bytes.len() as u64);
        Ok(())
    }

    pub fn finalize_upload(&mut self, msg: &FileCompleteMsg) -> FileCompleteMsg {
        let Some(mut up) = self.uploads.remove(&msg.transfer_id) else {
            return FileCompleteMsg {
                transfer_id: msg.transfer_id.clone(),
                total_size: 0,
                sha256_hex: String::new(),
                ok: false,
                error: Some("传输会话不存在".to_string()),
            };
        };
        let _ = up.file.flush();
        let _ = up.file.seek(SeekFrom::Start(0));
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 65536];
        loop {
            match up.file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => break,
            }
        }
        let actual_sha = hex::encode(hasher.finalize());
        drop(up.file);

        if !msg.sha256_hex.is_empty() && !actual_sha.eq_ignore_ascii_case(&msg.sha256_hex) {
            let _ = std::fs::remove_file(&up.part_path);
            return FileCompleteMsg {
                transfer_id: msg.transfer_id.clone(),
                total_size: up.total_size,
                sha256_hex: actual_sha,
                ok: false,
                error: Some("SHA-256 校验失败，临时文件已丢弃".to_string()),
            };
        }

        let _ = std::fs::remove_file(&up.final_path);
        match std::fs::rename(&up.part_path, &up.final_path) {
            Ok(()) => FileCompleteMsg {
                transfer_id: msg.transfer_id.clone(),
                total_size: up.received,
                sha256_hex: actual_sha,
                ok: true,
                error: None,
            },
            Err(e) => FileCompleteMsg {
                transfer_id: msg.transfer_id.clone(),
                total_size: up.received,
                sha256_hex: actual_sha,
                ok: false,
                error: Some(format!("原子落盘失败: {e}")),
            },
        }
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
        assert_eq!(sanitize_filename("report_2026.pdf").unwrap(), "report_2026.pdf");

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
}
