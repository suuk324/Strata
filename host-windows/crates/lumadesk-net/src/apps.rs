//! Pure user-mode Quick Launch application discovery & launcher for Strata v2.10+.
//! Enumerates Desktop and Start Menu `.lnk` shortcuts safely without scanning private documents.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use lumadesk_proto::control::QuickAppInfo;
use sha2::{Digest, Sha256};

const SKIP_KEYWORDS: &[&str] = &[
    "uninstall",
    "uninst",
    "remove",
    "repair",
    "readme",
    "manual",
    "help",
    "license",
    "website",
    "homepage",
    "documentation",
    "command prompt",
    "developer command",
    "powershell",
    "卸载",
    "帮助",
    "说明",
    "文档",
    "官网",
    "更新程序",
    "修复",
];

fn should_skip_shortcut_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() || lower.starts_with('.') {
        return true;
    }
    SKIP_KEYWORDS.iter().any(|k| lower.contains(k))
}

fn allowed_shortcut_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        roots.push(PathBuf::from(&profile).join("Desktop"));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        roots.push(PathBuf::from(&public).join("Desktop"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(
            PathBuf::from(&appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        roots.push(
            PathBuf::from(&progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    roots
}

fn collect_lnk_in_dir(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 2 || out.len() >= 96 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < 2 {
                collect_lnk_in_dir(&path, depth + 1, out);
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
        {
            out.push(path);
        }
    }
}

/// Enumerates up to 20 clean Desktop & Start Menu `.lnk` applications (Desktop prioritized).
pub fn enumerate_quick_launch_apps() -> Vec<QuickAppInfo> {
    let mut raw_paths = Vec::new();
    for root in allowed_shortcut_roots() {
        if root.exists() {
            collect_lnk_in_dir(&root, 0, &mut raw_paths);
        }
    }

    let mut seen_names = HashSet::new();
    let mut apps = Vec::new();
    for path in raw_paths {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let clean_name = stem.trim().to_string();
        if should_skip_shortcut_name(&clean_name) {
            continue;
        }
        let key = clean_name.to_lowercase();
        if !seen_names.insert(key) {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        let mut hasher = Sha256::new();
        hasher.update(path_str.to_lowercase().as_bytes());
        let id = hex::encode(&hasher.finalize()[..6]);
        apps.push(QuickAppInfo {
            id,
            name: clean_name,
            path: path_str,
            icon_png_b64: None,
        });
        if apps.len() >= 20 {
            break;
        }
    }
    apps
}

/// Safely launches an existing `.lnk` shortcut located strictly under Desktop or Start Menu roots.
pub fn launch_quick_app(raw_path: &str) -> Result<()> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("应用路径为空"));
    }
    let candidate = std::fs::canonicalize(Path::new(trimmed))
        .map_err(|_| anyhow!("未找到目标应用快捷方式"))?;
    let is_lnk = candidate
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
    if !is_lnk {
        return Err(anyhow!("仅允许通过受信任的快捷方式启动应用"));
    }
    let in_allowed_root = allowed_shortcut_roots().into_iter().any(|root| {
        std::fs::canonicalize(&root)
            .map(|canon_root| candidate.starts_with(&canon_root))
            .unwrap_or(false)
    });
    if !in_allowed_root {
        return Err(anyhow!("目标不在桌面或开始菜单允许范围内"));
    }

    std::process::Command::new("explorer.exe")
        .arg(&candidate)
        .spawn()
        .map_err(|e| anyhow!("启动应用失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_uninstallers_and_rejects_non_shortcut_paths() {
        assert!(should_skip_shortcut_name("Uninstall Foo"));
        assert!(should_skip_shortcut_name("卸载某某软件"));
        assert!(should_skip_shortcut_name("Windows PowerShell"));
        assert!(!should_skip_shortcut_name("Steam"));
        assert!(!should_skip_shortcut_name("微信"));

        assert!(launch_quick_app(r"C:\Windows\System32\cmd.exe").is_err());
        assert!(launch_quick_app("").is_err());
    }
}
