use std::sync::OnceLock;
use anyhow::Result;
use lumadesk_proto::control::CaptureWindowInfo;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GA_ROOT, GWL_EXSTYLE, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};

pub fn supports_window_capture() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        std::thread::spawn(|| unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().unwrap_or(false)
        })
        .join()
        .unwrap_or(false)
    })
}

pub fn enumerate_capture_windows() -> Result<Vec<CaptureWindowInfo>> {
    super::ensure_dpi_aware();
    let mut windows = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect_window),
            LPARAM((&mut windows as *mut Vec<CaptureWindowInfo>) as isize),
        )?;
    }
    Ok(windows)
}

unsafe extern "system" fn collect_window(hwnd: HWND, collected: LPARAM) -> BOOL {
    let windows = &mut *(collected.0 as *mut Vec<CaptureWindowInfo>);
    if let Some((title, rect)) = describe_window(hwnd) {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        windows.push(CaptureWindowInfo {
            hwnd: hwnd.0 as usize as u64,
            title,
            process_name: process_name(pid),
            width: (rect.right - rect.left) as u32,
            height: (rect.bottom - rect.top) as u32,
        });
    }
    true.into()
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let path = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(process);
        if path.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        std::path::Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned()
    }
}

pub(crate) fn window_handle(value: u64) -> Option<HWND> {
    let raw = usize::try_from(value).ok()?;
    (raw != 0).then_some(HWND(raw as _))
}

pub fn capture_window_exists(value: u64) -> bool {
    window_handle(value).and_then(describe_window).is_some()
}

pub(crate) fn describe_window(hwnd: HWND) -> Option<(String, RECT)> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || hwnd == GetShellWindow()
            || GetAncestor(hwnd, GA_ROOT) != hwnd
        {
            return None;
        }
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_TOOLWINDOW.0 != 0 && style & WS_EX_APPWINDOW.0 == 0 {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        if cloaked != 0 {
            return None;
        }
        let mut title = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut title);
        if len <= 0 {
            return None;
        }
        let title = String::from_utf16_lossy(&title[..len as usize])
            .trim()
            .to_owned();
        let rect = window_rect(hwnd)?;
        (!title.is_empty()).then_some((title, rect))
    }
}

pub(crate) fn window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut rect = RECT::default();
        let dwm = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        );
        if dwm.is_err() {
            GetWindowRect(hwnd, &mut rect).ok()?;
        }
        (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn enumerates_unique_visible_window_targets() {
        let mut handles = HashSet::new();
        for window in enumerate_capture_windows().unwrap() {
            assert!(window.hwnd != 0 && handles.insert(window.hwnd));
            assert!(window.width > 0 && window.height > 0);
            assert!(!window.title.is_empty());
        }
        assert!(!capture_window_exists(0));
    }
}
