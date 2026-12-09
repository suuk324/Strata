//! Zero-Black-Screen Multi-Monitor Privacy Curtain (V5 M4).
//! - Creates ONE click-through topmost borderless Win32 window per physical monitor.
//! - Calls `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` on every window so the local
//!   monitor displays pure black or a privacy shield wallpaper while DXGI/WGC captures the real
//!   desktop seamlessly for the remote iPad/iPhone!
//! - Registers global emergency hotkey `Ctrl + Alt + Home` to immediately clear all curtains & lock PC.
//! - Zero driver / topology modifications: crashing or killing the process immediately vanishes all curtains!

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use lumadesk_capture::enumerate_displays;
use tracing::{info, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_BOLD,
    PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, VK_HOME,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
    ShowWindow, TranslateMessage, LWA_ALPHA, MSG, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE,
    WM_HOTKEY, WM_PAINT, WM_USER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_CURTAIN_CLOSE: u32 = WM_USER + 42;
const HOTKEY_UNLOCK_ID: i32 = 0x4C44;

static WALLPAPER_MODE: AtomicBool = AtomicBool::new(false);
static ACTIVE_CURTAIN: Mutex<Option<CurtainHandle>> = Mutex::new(None);

struct CurtainHandle {
    hwnds: Arc<Mutex<Vec<isize>>>,
    stopping: Arc<AtomicBool>,
    thread_handle: Option<thread::JoinHandle<()>>,
}

/// Applies the requested privacy mode: `"off"`, `"black"`, or `"wallpaper"`.
pub fn apply_privacy_mode(mode: &str) {
    match mode {
        "black" => {
            WALLPAPER_MODE.store(false, Ordering::Relaxed);
            ensure_curtain_active();
        }
        "wallpaper" => {
            WALLPAPER_MODE.store(true, Ordering::Relaxed);
            ensure_curtain_active();
        }
        _ => {
            disable_privacy_curtain();
        }
    }
}

/// Emergency & clean-disconnect teardown: immediately destroys all privacy curtains.
pub fn disable_privacy_curtain() {
    let handle_opt = ACTIVE_CURTAIN.lock().unwrap().take();
    if let Some(mut handle) = handle_opt {
        handle.stopping.store(true, Ordering::Release);
        let hwnds: Vec<isize> = handle.hwnds.lock().unwrap().clone();
        for raw in hwnds {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw as *mut core::ffi::c_void),
                    WM_CURTAIN_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(th) = handle.thread_handle.take() {
            let _ = th.join();
        }
        info!("Privacy curtain disabled cleanly across all monitors");
    }
}

fn ensure_curtain_active() {
    // Recreate cleanly so mode changes (black <-> wallpaper) repaint immediately
    disable_privacy_curtain();

    let displays = enumerate_displays().unwrap_or_default();
    if displays.is_empty() {
        return;
    }
    let rects: Vec<RECT> = displays.into_iter().map(|d| d.rect).collect();
    let hwnds = Arc::new(Mutex::new(Vec::<isize>::new()));
    let hwnds_bg = hwnds.clone();
    let stopping = Arc::new(AtomicBool::new(false));
    let stopping_bg = stopping.clone();

    let th = thread::Builder::new()
        .name("lumadesk-privacy".to_string())
        .spawn(move || {
            run_curtain_loop(rects, hwnds_bg, stopping_bg);
        })
        .ok();

    *ACTIVE_CURTAIN.lock().unwrap() = Some(CurtainHandle {
        hwnds,
        stopping,
        thread_handle: th,
    });
}

fn run_curtain_loop(rects: Vec<RECT>, hwnds_store: Arc<Mutex<Vec<isize>>>, stopping: Arc<AtomicBool>) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("LumaDeskPrivacyCurtainV5");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(curtain_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_TOPMOST
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let mut created = Vec::new();
        for (idx, r) in rects.iter().enumerate() {
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            if let Ok(hwnd) = CreateWindowExW(
                ex_style,
                class_name,
                w!("Strata Remote Privacy Curtain"),
                WS_POPUP,
                r.left,
                r.top,
                w,
                h,
                HWND::default(),
                None,
                hinst,
                None,
            ) {
                // Opaque local overlay, completely INVISIBLE to DXGI/WGC screen capture!
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    warn!("SetWindowDisplayAffinity failed on curtain monitor {idx}: {e}");
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                if idx == 0 {
                    let _ = RegisterHotKey(
                        hwnd,
                        HOTKEY_UNLOCK_ID,
                        MOD_CONTROL | MOD_ALT,
                        VK_HOME.0 as u32,
                    );
                }
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                created.push(hwnd);
            }
        }

        if created.is_empty() {
            return;
        }
        {
            let mut g = hwnds_store.lock().unwrap();
            *g = created.iter().map(|h| h.0 as isize).collect();
        }
        info!(
            "Privacy curtain active on {} monitor(s) with WDA_EXCLUDEFROMCAPTURE (Ctrl+Alt+Home to unlock)",
            created.len()
        );

        let mut msg = MSG::default();
        while !stopping.load(Ordering::Acquire)
            && GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0
        {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        for (idx, hwnd) in created.into_iter().enumerate() {
            if idx == 0 {
                let _ = UnregisterHotKey(hwnd, HOTKEY_UNLOCK_ID);
            }
            let _ = DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn curtain_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let is_wallpaper = WALLPAPER_MODE.load(Ordering::Relaxed);
            // Deep obsidian slate for wallpaper mode, pure #000000 for black mode
            let bg_color = if is_wallpaper {
                COLORREF(0x001E1712) // BGR for #12171E
            } else {
                COLORREF(0x00000000)
            };
            let brush = CreateSolidBrush(bg_color);
            FillRect(hdc, &ps.rcPaint, brush);
            let _ = DeleteObject(brush);

            if is_wallpaper {
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00F0E4D8));
                let font = CreateFontW(
                    28,
                    0,
                    0,
                    0,
                    FW_BOLD.0 as i32,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    0,
                    0,
                    PCWSTR(w!("Microsoft YaHei UI").as_ptr()),
                );
                let old_font = SelectObject(hdc, font);
                let mut text: Vec<u16> = "Strata Remote · 隐私防窥保护中（按 Ctrl + Alt + Home 立即解除并锁屏）"
                    .encode_utf16()
                    .collect();
                let mut rc = ps.rcPaint;
                DrawTextW(hdc, &mut text, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(hdc, old_font);
                let _ = DeleteObject(font);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_UNLOCK_ID {
                info!("Emergency privacy unlock hotkey Ctrl+Alt+Home pressed -> clearing curtain & locking PC");
                PostQuitMessage(0);
                let _ = lumadesk_input::lock_workstation();
            }
            LRESULT(0)
        }
        WM_CURTAIN_CLOSE => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
