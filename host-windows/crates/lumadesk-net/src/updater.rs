//! Windows desktop self-updater backed by GitHub Releases API + SHA-256 verification.

use std::cmp::Ordering;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;

pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/suuk324/StrataRemote/releases/latest";
pub const GITHUB_RELEASES_PAGE_URL: &str =
    "https://github.com/suuk324/StrataRemote/releases/latest";

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    ReadyToRestart,
    ManualRequired,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatusSnapshot {
    pub state: UpdateState,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub release_url: String,
    pub release_notes: String,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub saved_path: Option<String>,
    pub message: Option<String>,
    pub checked_at_unix: u64,
}

impl Default for UpdateStatusSnapshot {
    fn default() -> Self {
        Self {
            state: UpdateState::Idle,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: None,
            has_update: false,
            release_url: GITHUB_RELEASES_PAGE_URL.to_string(),
            release_notes: String::new(),
            asset_name: None,
            download_url: None,
            expected_sha256: None,
            downloaded_bytes: 0,
            total_bytes: 0,
            saved_path: None,
            message: None,
            checked_at_unix: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    nums: Vec<u64>,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.trim().to_string()).filter(|s| !s.is_empty())),
        None => (without_build, None),
    };
    let mut nums = Vec::new();
    for part in core.split('.') {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    if nums.is_empty() {
        return None;
    }
    Some(ParsedSemver { nums, pre })
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                if pa == pb {
                    continue;
                }
                let a_num = pa.parse::<u64>().ok();
                let b_num = pb.parse::<u64>().ok();
                let ord = match (a_num, b_num) {
                    (Some(na), Some(nb)) => na.cmp(&nb),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Compares two semver strings (`v5.1.1` vs `5.1.0`), ignoring leading `v` and `+build` metadata.
pub fn compare_semver(latest: &str, current: &str) -> Option<Ordering> {
    let a = parse_semver(latest)?;
    let b = parse_semver(current)?;
    let len = a.nums.len().max(b.nums.len());
    for i in 0..len {
        let va = *a.nums.get(i).unwrap_or(&0);
        let vb = *b.nums.get(i).unwrap_or(&0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            non_eq => return Some(non_eq),
        }
    }
    Some(match (&a.pre, &b.pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => compare_prerelease(pa, pb),
    })
}

fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let hex_part = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim());
    if hex_part.len() == 64 && hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_sha256_from_body(body: &str, asset_name: &str) -> Option<String> {
    for line in body.lines() {
        if !line.contains(asset_name) {
            continue;
        }
        for token in line.split(|c: char| !c.is_ascii_hexdigit() && c != ':') {
            if let Some(hex) = normalize_sha256_hex(token) {
                return Some(hex);
            }
        }
    }
    None
}

fn select_windows_host_asset(release: &GithubRelease) -> Option<(&GithubAsset, Option<String>)> {
    let asset = release.assets.iter().find(|a| {
        a.name.starts_with("StrataRemote-Host-Windows-")
            && a.name.to_ascii_lowercase().ends_with(".exe")
            && !a.browser_download_url.is_empty()
    })?;
    let sha = asset
        .digest
        .as_deref()
        .and_then(normalize_sha256_hex)
        .or_else(|| extract_sha256_from_body(&release.body, &asset.name));
    Some((asset, sha))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".strata-write-probe-{}.tmp", Uuid::new_v4()));
    match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn readonly_fallback_update_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Strata").join("updates")
}

/// Best-effort cleanup of `<exe>.old` and sibling `*.old` binaries left after self-update.
pub fn cleanup_stale_old_binaries() {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--old-exe" {
            if let Some(old_path) = args.next() {
                let _ = std::fs::remove_file(PathBuf::from(old_path));
            }
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let own_old = PathBuf::from(format!("{}.old", exe.to_string_lossy()));
    let _ = std::fs::remove_file(&own_old);
    if let Some(dir) = exe.parent() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("old"))
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

pub struct UpdateManager {
    api_url: String,
    status: Arc<Mutex<UpdateStatusSnapshot>>,
    install_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Default for UpdateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateManager {
    pub fn new() -> Self {
        Self::with_api_url(GITHUB_LATEST_RELEASE_URL.to_string())
    }

    pub fn with_api_url(api_url: String) -> Self {
        Self {
            api_url,
            status: Arc::new(Mutex::new(UpdateStatusSnapshot::default())),
            install_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn snapshot(&self) -> UpdateStatusSnapshot {
        self.status.lock().unwrap().clone()
    }

    fn build_http_client() -> Result<reqwest::Client> {
        reqwest::Client::builder()
            .user_agent(format!("StrataRemote-Host/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .context("构建 HTTP 客户端失败")
    }

    pub async fn check_for_update(&self) -> UpdateStatusSnapshot {
        {
            let mut g = self.status.lock().unwrap();
            if matches!(g.state, UpdateState::Downloading | UpdateState::Verifying) {
                return g.clone();
            }
            g.state = UpdateState::Checking;
            g.message = Some("正在检查最新版本...".to_string());
        }

        let res = self.check_for_update_inner().await;
        let mut g = self.status.lock().unwrap();
        match res {
            Ok(updated) => {
                *g = updated;
            }
            Err(err) => {
                g.state = UpdateState::Error;
                g.has_update = false;
                g.checked_at_unix = now_unix();
                g.message = Some(format!("检查更新失败：{err}"));
            }
        }
        g.clone()
    }

    async fn check_for_update_inner(&self) -> Result<UpdateStatusSnapshot> {
        let client = Self::build_http_client()?;
        let resp = client
            .get(&self.api_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .context("请求 GitHub Releases 失败")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("GitHub Releases 返回 HTTP {status}"));
        }
        let release: GithubRelease = resp.json().await.context("解析版本元数据失败")?;
        if release.draft || release.prerelease {
            return Err(anyhow!("最新条目不是正式发布版"));
        }

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        let latest_clean = release.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
        let cmp = compare_semver(&release.tag_name, &current_version)
            .ok_or_else(|| anyhow!("无法解析发布版本号: {}", release.tag_name))?;
        let release_url = if release.html_url.trim().is_empty() {
            GITHUB_RELEASES_PAGE_URL.to_string()
        } else {
            release.html_url.clone()
        };

        if cmp != Ordering::Greater {
            return Ok(UpdateStatusSnapshot {
                state: UpdateState::UpToDate,
                current_version,
                latest_version: Some(latest_clean),
                has_update: false,
                release_url,
                release_notes: release.body,
                asset_name: None,
                download_url: None,
                expected_sha256: None,
                downloaded_bytes: 0,
                total_bytes: 0,
                saved_path: None,
                message: Some("当前已是最新版本".to_string()),
                checked_at_unix: now_unix(),
            });
        }

        let Some((asset, expected_sha256)) = select_windows_host_asset(&release) else {
            return Ok(UpdateStatusSnapshot {
                state: UpdateState::Available,
                current_version,
                latest_version: Some(latest_clean.clone()),
                has_update: true,
                release_url,
                release_notes: release.body,
                asset_name: None,
                download_url: None,
                expected_sha256: None,
                downloaded_bytes: 0,
                total_bytes: 0,
                saved_path: None,
                message: Some(format!(
                    "发现新版本 {latest_clean}，但未找到 Windows 安装包资产，请打开 GitHub 发布页手动下载"
                )),
                checked_at_unix: now_unix(),
            });
        };
        let asset_name = asset.name.clone();
        let download_url = asset.browser_download_url.clone();
        let asset_size = asset.size;

        Ok(UpdateStatusSnapshot {
            state: UpdateState::Available,
            current_version,
            latest_version: Some(latest_clean.clone()),
            has_update: true,
            release_url,
            release_notes: release.body,
            asset_name: Some(asset_name),
            download_url: Some(download_url),
            expected_sha256,
            downloaded_bytes: 0,
            total_bytes: asset_size,
            saved_path: None,
            message: Some(format!("发现新版本 v{latest_clean}")),
            checked_at_unix: now_unix(),
        })
    }

    /// Starts update installation in the background and immediately returns current status.
    /// If already downloading/verifying, returns current state idempotently.
    pub fn start_install(self: &Arc<Self>) -> UpdateStatusSnapshot {
        let cur = self.snapshot();
        if matches!(cur.state, UpdateState::Downloading | UpdateState::Verifying) {
            return cur;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _ = this.install_update().await;
        });
        self.snapshot()
    }

    pub async fn install_update(&self) -> UpdateStatusSnapshot {
        let _guard = self.install_lock.lock().await;
        let current_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                let mut g = self.status.lock().unwrap();
                g.state = UpdateState::Error;
                g.message = Some(format!("无法定位当前程序路径: {err}"));
                return g.clone();
            }
        };
        self.install_update_into(&current_exe, true).await
    }

    async fn install_update_into(&self, target_exe: &Path, spawn_replacement: bool) -> UpdateStatusSnapshot {
        let mut snap = self.snapshot();
        if !snap.has_update || snap.download_url.is_none() {
            snap = self.check_for_update().await;
        }
        if !snap.has_update {
            return snap;
        }
        let Some(download_url) = snap.download_url.clone() else {
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::ManualRequired;
            g.message = Some("未找到自动更新安装包，请从 GitHub 发布页手动下载".to_string());
            return g.clone();
        };
        let asset_name = snap
            .asset_name
            .clone()
            .unwrap_or_else(|| "StrataRemote-Host-Windows.exe".to_string());
        let Some(expected_sha256) = snap.expected_sha256.clone() else {
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::Error;
            g.message = Some("发布资产缺少 SHA-256 校验摘要，出于安全原因已中止自动更新".to_string());
            return g.clone();
        };

        let exe_dir = target_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let writable = is_dir_writable(&exe_dir);
        let dest_dir = if writable {
            exe_dir
        } else {
            let fallback = readonly_fallback_update_dir();
            if let Err(err) = std::fs::create_dir_all(&fallback) {
                let mut g = self.status.lock().unwrap();
                g.state = UpdateState::Error;
                g.message = Some(format!("创建更新下载目录失败: {err}"));
                return g.clone();
            }
            fallback
        };
        let part_path = dest_dir.join(format!(".strata-update-{}.part", Uuid::new_v4()));

        {
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::Downloading;
            g.downloaded_bytes = 0;
            g.saved_path = None;
            g.message = Some(format!("正在下载 {asset_name}..."));
        }

        let dl_res = self
            .download_and_verify(&download_url, &part_path, &expected_sha256, snap.total_bytes)
            .await;

        if let Err(err) = dl_res {
            let _ = std::fs::remove_file(&part_path);
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::Error;
            g.message = Some(format!("更新失败：{err}"));
            return g.clone();
        }

        if !writable {
            let final_manual = dest_dir.join(&asset_name);
            let _ = std::fs::remove_file(&final_manual);
            if let Err(err) = std::fs::rename(&part_path, &final_manual) {
                let _ = std::fs::remove_file(&part_path);
                let mut g = self.status.lock().unwrap();
                g.state = UpdateState::Error;
                g.message = Some(format!("保存更新包失败：{err}"));
                return g.clone();
            }
            let path_str = final_manual.to_string_lossy().into_owned();
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::ManualRequired;
            g.saved_path = Some(path_str.clone());
            g.message = Some(format!(
                "当前安装目录只读，已完成 SHA-256 校验并保存到：{path_str}，请右键以管理员身份运行完成更新"
            ));
            return g.clone();
        }

        // In-place replacement: rename running exe -> `<exe>.old`, move verified `.part` -> `<exe>`.
        let old_exe = PathBuf::from(format!("{}.old", target_exe.to_string_lossy()));
        let _ = std::fs::remove_file(&old_exe);
        if target_exe.exists() {
            if let Err(err) = std::fs::rename(target_exe, &old_exe) {
                let _ = std::fs::remove_file(&part_path);
                let mut g = self.status.lock().unwrap();
                g.state = UpdateState::Error;
                g.message = Some(format!("替换当前程序失败（无法重命名旧文件）：{err}"));
                return g.clone();
            }
        }
        if let Err(err) = std::fs::rename(&part_path, target_exe) {
            let _ = std::fs::rename(&old_exe, target_exe);
            let _ = std::fs::remove_file(&part_path);
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::Error;
            g.message = Some(format!("写入新版本程序失败：{err}"));
            return g.clone();
        }

        let target_str = target_exe.to_string_lossy().into_owned();
        if spawn_replacement {
            info!("Spawning updated host binary from {}", target_str);
            if let Err(err) = std::process::Command::new(target_exe)
                .arg("--updated-from")
                .arg(env!("CARGO_PKG_VERSION"))
                .arg("--old-exe")
                .arg(&old_exe)
                .spawn()
            {
                warn!("Spawn updated binary failed: {err}");
                let mut g = self.status.lock().unwrap();
                g.state = UpdateState::Error;
                g.saved_path = Some(target_str);
                g.message = Some(format!("新版本已就位，但自动重启失败：{err}，请手动重新打开软件"));
                return g.clone();
            }
        }

        let mut g = self.status.lock().unwrap();
        g.state = UpdateState::ReadyToRestart;
        g.saved_path = Some(target_str);
        g.message = Some("新版本已完成校验并正在重启切换...".to_string());
        g.clone()
    }

    async fn download_and_verify(
        &self,
        url: &str,
        part_path: &Path,
        expected_sha256: &str,
        fallback_total: u64,
    ) -> Result<()> {
        let client = Self::build_http_client()?;
        let mut resp = client
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .context("连接安装包下载地址失败")?;
        if !resp.status().is_success() {
            return Err(anyhow!("下载返回 HTTP {}", resp.status()));
        }
        let total = resp.content_length().unwrap_or(fallback_total);
        {
            let mut g = self.status.lock().unwrap();
            g.total_bytes = total;
        }

        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(part_path)
            .context("创建临时下载文件失败")?;
        let mut hasher = Sha256::new();
        let mut downloaded = 0u64;
        while let Some(bytes) = resp.chunk().await.context("下载流中断")? {
            file.write_all(&bytes).context("写入下载文件失败")?;
            hasher.update(&bytes);
            downloaded += bytes.len() as u64;
            let mut g = self.status.lock().unwrap();
            g.downloaded_bytes = downloaded;
        }
        file.flush()?;
        drop(file);

        {
            let mut g = self.status.lock().unwrap();
            g.state = UpdateState::Verifying;
            g.message = Some("正在校验安装包 SHA-256 完整性...".to_string());
        }

        let actual = hex::encode(hasher.finalize());
        if actual != expected_sha256 {
            return Err(anyhow!(
                "SHA-256 校验不匹配（预期 {expected_sha256}，实际 {actual}）"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn semver_comparator_handles_prefixes_prereleases_and_multi_digit() {
        assert_eq!(compare_semver("v5.1.1", "5.1.0"), Some(Ordering::Greater));
        assert_eq!(compare_semver("v5.10.0", "v5.2.9"), Some(Ordering::Greater));
        assert_eq!(compare_semver("5.1.0", "v5.1.0"), Some(Ordering::Equal));
        assert_eq!(compare_semver("5.1.1-beta.1", "5.1.1"), Some(Ordering::Less));
        assert_eq!(compare_semver("5.1.1+build.32", "5.1.0"), Some(Ordering::Greater));
        assert_eq!(compare_semver("5.0.9", "5.1.0"), Some(Ordering::Less));
        assert_eq!(compare_semver("not-a-version", "5.1.0"), None);
    }

    #[tokio::test]
    async fn updater_check_download_sha256_verify_and_in_place_replace() {
        let binary_payload = b"MZ-MOCK-STRATA-HOST-5.9.9-BINARY".to_vec();
        let good_sha = hex::encode(Sha256::digest(&binary_payload));

        // 1. Success flow over local HTTP mock
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release_json = serde_json::json!({
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/suuk324/StrataRemote/releases/tag/v9.9.9",
            "body": "v9.9.9 release notes",
            "prerelease": false,
            "draft": false,
            "assets": [{
                "name": "StrataRemote-Host-Windows-9.9.9-x64.exe",
                "browser_download_url": format!("http://{addr}/download.exe"),
                "size": binary_payload.len(),
                "digest": format!("sha256:{good_sha}")
            }]
        })
        .to_string();

        let payload_c = binary_payload.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /latest ") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        release_json.len(),
                        release_json
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_c.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(&payload_c).await.unwrap();
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("strata-upd-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe_path = dir.join("lumadesk-host.exe");
        std::fs::write(&exe_path, b"OLD-HOST-EXE").unwrap();

        let mgr = UpdateManager::with_api_url(format!("http://{addr}/latest"));
        let check = mgr.check_for_update().await;
        assert_eq!(check.state, UpdateState::Available);
        assert!(check.has_update);
        assert_eq!(check.latest_version.as_deref(), Some("9.9.9"));
        assert_eq!(check.expected_sha256.as_deref(), Some(good_sha.as_str()));

        let installed = mgr.install_update_into(&exe_path, false).await;
        assert_eq!(installed.state, UpdateState::ReadyToRestart, "{installed:?}");
        assert_eq!(std::fs::read(&exe_path).unwrap(), binary_payload);
        let old_path = PathBuf::from(format!("{}.old", exe_path.to_string_lossy()));
        assert_eq!(std::fs::read(&old_path).unwrap(), b"OLD-HOST-EXE");
        srv.await.unwrap();

        // 2. Tampered download fails SHA-256 check and preserves existing exe
        let listener_bad = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_bad = listener_bad.local_addr().unwrap();
        let bad_release = serde_json::json!({
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/suuk324/StrataRemote/releases/tag/v9.9.9",
            "body": "",
            "prerelease": false,
            "draft": false,
            "assets": [{
                "name": "StrataRemote-Host-Windows-9.9.9-x64.exe",
                "browser_download_url": format!("http://{addr_bad}/bad.exe"),
                "size": 10,
                "digest": format!("sha256:{}", "0".repeat(64))
            }]
        })
        .to_string();
        let srv_bad = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener_bad.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /latest ") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        bad_release.len(),
                        bad_release
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let body = b"CORRUPTED!";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(body).await.unwrap();
                }
            }
        });
        let mgr_bad = UpdateManager::with_api_url(format!("http://{addr_bad}/latest"));
        let res_bad = mgr_bad.install_update_into(&exe_path, false).await;
        assert_eq!(res_bad.state, UpdateState::Error);
        assert!(res_bad.message.as_deref().unwrap_or("").contains("SHA-256"));
        assert_eq!(std::fs::read(&exe_path).unwrap(), binary_payload);
        srv_bad.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
