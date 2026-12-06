//! Pure user-mode Quick Launch v2 discovery, real 64x64 PNG icon extraction & safe launcher.
//!
//! Improvements over v2.10:
//! - Uses `SHGetKnownFolderPath` (`FOLDERID_Desktop`, `FOLDERID_PublicDesktop`, `FOLDERID_Programs`,
//!   `FOLDERID_CommonPrograms`) so OneDrive Known Folder Move (`OneDrive\Desktop`) is always discovered.
//! - Scans both `.lnk` shortcuts and validated game `.url` shortcuts (`steam://`, `com.epicgames.launcher://`).
//! - Extracts crisp 64x64 transparent PNG icons via `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)`
//!   (no shortcut arrow overlay, strict `DeleteObject(HBITMAP)` cleanup, 5-minute in-memory cache).
//! - Fixes Chinese keyword filtering so apps like `腾讯文档` / `WPS文档` / `金山文档` are preserved.
//! - Maintains a server-side `id -> clean PathBuf` registry (stripping `\\?\` verbatim prefix) and
//!   launches via `ShellExecuteW("open", ...)` checking return `> 32` (never trusting raw client paths).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, Result};
use base64::Engine as _;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::ImageEncoder;
use lumadesk_proto::control::QuickAppInfo;
use sha2::{Digest, Sha256};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, SIZE};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
    IShellItemImageFactory, SHCreateItemFromParsingName, SHGetKnownFolderPath, ShellExecuteW,
    KNOWN_FOLDER_FLAG, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const MAX_QUICK_APPS: usize = 24;
const CACHE_TTL: Duration = Duration::from_secs(300);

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
    "使用说明",
    "说明文档",
    "帮助文档",
    "更新日志",
    "官网",
    "更新程序",
    "修复",
];

struct RegistryCache {
    refreshed_at: Instant,
    apps: Vec<QuickAppInfo>,
    by_id: HashMap<String, PathBuf>,
    icon_cache: HashMap<(String, u64), Option<String>>,
}

static REGISTRY: OnceLock<Mutex<Option<RegistryCache>>> = OnceLock::new();

fn registry_mutex() -> &'static Mutex<Option<RegistryCache>> {
    REGISTRY.get_or_init(|| Mutex::new(None))
}

fn should_skip_shortcut_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() || lower.starts_with('.') {
        return true;
    }
    SKIP_KEYWORDS.iter().any(|k| lower.contains(k))
}

/// Strips Windows `\\?\` verbatim path prefix that breaks `ShellExecuteW` and `explorer.exe`.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn wide_to_path(pw: PWSTR) -> Option<PathBuf> {
    if pw.0.is_null() {
        return None;
    }
    unsafe {
        let mut len = 0usize;
        while *pw.0.add(len) != 0 && len < 4096 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pw.0, len));
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let pw = SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0), HANDLE::default()).ok()?;
        let path = wide_to_path(pw);
        CoTaskMemFree(Some(pw.0 as *const _));
        path
    }
}

fn allowed_shortcut_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        let key = p.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            roots.push(p);
        }
    };

    // Prioritize User Desktop (automatically handles OneDrive Known Folder Move!), then Public Desktop, then Start Menu.
    for folder in [
        &FOLDERID_Desktop,
        &FOLDERID_PublicDesktop,
        &FOLDERID_Programs,
        &FOLDERID_CommonPrograms,
    ] {
        if let Some(p) = known_folder_path(folder) {
            push_unique(p);
        }
    }

    // Fallback to standard env vars in case shell API is restricted in headless CI/service contexts.
    if let Ok(profile) = std::env::var("USERPROFILE") {
        push_unique(PathBuf::from(&profile).join("Desktop"));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        push_unique(PathBuf::from(&public).join("Desktop"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        push_unique(
            PathBuf::from(&appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        push_unique(
            PathBuf::from(&progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    roots
}

/// Validates that a `.url` shortcut only launches trusted game launchers (Steam / Epic / Uplay / GOG),
/// preventing arbitrary browser bookmarks or `http://` links from cluttering Quick Launch.
pub fn is_trusted_game_url_content(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("URL=")
            .or_else(|| trimmed.strip_prefix("url="))
        {
            let lower = rest.trim().to_lowercase();
            return lower.starts_with("steam://rungameid/")
                || lower.starts_with("com.epicgames.launcher://")
                || lower.starts_with("uplay://launch/")
                || lower.starts_with("battlenet://")
                || lower.starts_with("origin://")
                || lower.starts_with("ea://")
                || lower.starts_with("xbox://");
        }
    }
    false
}

fn is_supported_shortcut_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if ext.eq_ignore_ascii_case("lnk") {
        return true;
    }
    if ext.eq_ignore_ascii_case("url") {
        if let Ok(text) = std::fs::read_to_string(path) {
            return is_trusted_game_url_content(&text);
        }
    }
    false
}

fn collect_shortcuts_in_dir(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 2 || out.len() >= 120 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if is_supported_shortcut_file(&path) {
            files.push(path);
        }
    }
    files.sort();
    for f in files {
        out.push(f);
        if out.len() >= 120 {
            return;
        }
    }
    if depth < 2 {
        subdirs.sort();
        for d in subdirs {
            collect_shortcuts_in_dir(&d, depth + 1, out);
            if out.len() >= 120 {
                return;
            }
        }
    }
}

/// Extracts a crisp 64x64 RGBA PNG icon from any `.lnk`/`.url` shortcut via `IShellItemImageFactory`
/// without shortcut arrow overlays. Must be called on a COM STA-initialized thread.
fn extract_shortcut_icon_png_b64(path: &Path) -> Option<String> {
    unsafe {
        let clean = strip_verbatim_prefix(path);
        let wide: Vec<u16> = clean
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbitmap: HBITMAP = factory
            .GetImage(
                SIZE { cx: 64, cy: 64 },
                SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY,
            )
            .ok()?;
        let png = hbitmap_to_png_b64(hbitmap);
        let _ = DeleteObject(hbitmap);
        png
    }
}

unsafe fn hbitmap_to_png_b64(hbitmap: HBITMAP) -> Option<String> {
    let mut bm = BITMAP::default();
    if GetObjectW(
        hbitmap,
        std::mem::size_of::<BITMAP>() as i32,
        Some((&mut bm as *mut BITMAP).cast()),
    ) == 0
    {
        return None;
    }
    let w = bm.bmWidth.clamp(1, 256) as u32;
    let h = bm.bmHeight.abs().clamp(1, 256) as u32;
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let hdc = GetDC(None);
    let scanlines = GetDIBits(
        hdc,
        hbitmap,
        0,
        h,
        Some(bgra.as_mut_ptr().cast()),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, hdc);
    if scanlines == 0 {
        return None;
    }

    // Convert BGRA -> RGBA and verify alpha isn't completely zeroed
    let mut has_alpha = false;
    let mut has_rgb = false;
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2); // B <-> R
        if px[3] != 0 {
            has_alpha = true;
        }
        if px[0] != 0 || px[1] != 0 || px[2] != 0 {
            has_rgb = true;
        }
    }
    if !has_rgb && !has_alpha {
        return None;
    }
    if !has_alpha {
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    let mut png_bytes = Vec::new();
    let enc = PngEncoder::new_with_quality(&mut png_bytes, CompressionType::Best, FilterType::Adaptive);
    enc.write_image(&bgra, w, h, image::ExtendedColorType::Rgba8)
        .ok()?;
    if png_bytes.is_empty() || png_bytes.len() > 24 * 1024 {
        return None;
    }
    Some(base64::engine::general_purpose::STANDARD.encode(png_bytes))
}

fn file_mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Enumerates up to 24 clean Desktop & Start Menu applications with real 64x64 PNG icons (cached 5 min).
pub fn enumerate_quick_launch_apps() -> Vec<QuickAppInfo> {
    let mut existing_icons = {
        let guard = registry_mutex().lock().unwrap();
        if let Some(ref cache) = *guard {
            if cache.refreshed_at.elapsed() < CACHE_TTL {
                return cache.apps.clone();
            }
            cache.icon_cache.clone()
        } else {
            HashMap::new()
        }
    };

    let mut raw_paths = Vec::new();
    for root in allowed_shortcut_roots() {
        if root.exists() {
            collect_shortcuts_in_dir(&root, 0, &mut raw_paths);
        }
    }

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let mut seen_names = HashSet::new();
    let mut entries = Vec::new();
    let mut by_id = HashMap::new();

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

        let clean_path = strip_verbatim_prefix(&path);
        let path_str = clean_path.to_string_lossy().into_owned();
        let mut hasher = Sha256::new();
        hasher.update(path_str.to_lowercase().as_bytes());
        let id = hex::encode(&hasher.finalize()[..6]);

        let cache_key = (path_str.to_lowercase(), file_mtime_secs(&clean_path));
        let icon_png_b64 = if let Some(cached) = existing_icons.get(&cache_key) {
            cached.clone()
        } else {
            let extracted = extract_shortcut_icon_png_b64(&clean_path);
            existing_icons.insert(cache_key, extracted.clone());
            extracted
        };

        by_id.insert(id.clone(), clean_path);
        entries.push(QuickAppInfo {
            id,
            name: clean_name,
            path: path_str,
            icon_png_b64,
        });
        if entries.len() >= MAX_QUICK_APPS {
            break;
        }
    }
    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }

    let out = entries.clone();
    *registry_mutex().lock().unwrap() = Some(RegistryCache {
        refreshed_at: Instant::now(),
        apps: entries,
        by_id,
        icon_cache: existing_icons,
    });
    out
}

/// Safely launches an application strictly by its server-validated `id` (never executing arbitrary client paths).
pub fn launch_quick_app_by_id(id: &str) -> Result<String> {
    let trimmed_id = id.trim();
    if trimmed_id.is_empty() {
        return Err(anyhow!("应用 ID 为空"));
    }

    let target = {
        let guard = registry_mutex().lock().unwrap();
        guard
            .as_ref()
            .and_then(|c| c.by_id.get(trimmed_id).cloned())
    };
    let clean_path = match target {
        Some(p) => p,
        None => {
            // Refresh registry once in case client cached app list before host restart
            let _ = enumerate_quick_launch_apps();
            let guard = registry_mutex().lock().unwrap();
            guard
                .as_ref()
                .and_then(|c| c.by_id.get(trimmed_id).cloned())
                .ok_or_else(|| anyhow!("未找到受信任的快捷启动目标，请刷新应用列表"))?
        }
    };

    if !clean_path.exists() || !is_supported_shortcut_file(&clean_path) {
        return Err(anyhow!("目标快捷方式已失效或不受支持"));
    }

    let wide_file: Vec<u16> = clean_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let wide_dir: Option<Vec<u16>> = clean_path.parent().map(|d| {
        d.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide_file.as_ptr()),
            PCWSTR::null(),
            wide_dir
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            SW_SHOWNORMAL,
        )
    };
    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }

    let code = hinst.0 as isize;
    if code <= 32 {
        return Err(anyhow!("ShellExecuteW 启动失败 (错误码 {code})"));
    }
    Ok(clean_path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_chinese_document_apps_and_filters_uninstallers() {
        assert!(should_skip_shortcut_name("Uninstall Foo"));
        assert!(should_skip_shortcut_name("卸载某某软件"));
        assert!(should_skip_shortcut_name("使用说明"));
        assert!(should_skip_shortcut_name("帮助文档"));
        assert!(should_skip_shortcut_name("Windows PowerShell"));

        // Crucial regression check: Chinese productivity apps containing "文档" MUST NOT be dropped
        assert!(!should_skip_shortcut_name("腾讯文档"));
        assert!(!should_skip_shortcut_name("金山文档"));
        assert!(!should_skip_shortcut_name("WPS 文档"));
        assert!(!should_skip_shortcut_name("Steam"));
        assert!(!should_skip_shortcut_name("微信"));
    }

    #[test]
    fn validates_game_url_shortcuts_and_strips_verbatim_prefix() {
        assert!(is_trusted_game_url_content("[InternetShortcut]\nURL=steam://rungameid/1091500\n"));
        assert!(is_trusted_game_url_content("[InternetShortcut]\nURL=com.epicgames.launcher://apps/foo\n"));
        assert!(!is_trusted_game_url_content("[InternetShortcut]\nURL=https://evil.example.com/\n"));

        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\Demo\Desktop\Steam.lnk")),
            PathBuf::from(r"C:\Users\Demo\Desktop\Steam.lnk")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\app.lnk")),
            PathBuf::from(r"\\server\share\app.lnk")
        );
    }

    #[test]
    fn rejects_unknown_id_and_empty_id_launches() {
        assert!(launch_quick_app_by_id("").is_err());
        assert!(launch_quick_app_by_id("nonexistent_id_12345").is_err());
    }
}
