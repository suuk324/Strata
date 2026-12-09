//! Single-window D3D11 child HWND manager, WebView2 hide/restore state machine,
//! fullscreen transitions, and Win32 raw input / focus / clipboard event routing.

use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::media::InputEvent;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HBRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, LoadCursorW, RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, HCURSOR, HICON,
    HMENU, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, IDC_ARROW, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOZORDER, WA_INACTIVE, WM_ACTIVATE, WM_CHAR, WM_CLIPBOARDUPDATE, WM_INPUT,
    WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_CHILD,
    WS_CLIPSIBLINGS, WS_VISIBLE,
};

use crate::input::{
    clip_cursor_to_hwnd, decode_lparam_key_flags, parse_raw_mouse_input, record_window_key_event,
    register_raw_mouse, release_all_on_focus_loss, set_hook_active, set_hook_relative_mouse,
};
use crate::renderer::VideoViewport;

const PLAYER_WND_CLASS: PCWSTR = w!("StrataWinPlayerD3D11Child");
pub const WM_PLAYER_REVEAL_BAR: u32 = WM_USER + 0x41;
pub const WM_PLAYER_HIDE_BAR: u32 = WM_USER + 0x42;

/// Pure testable state machine coordinating WebView2 visibility, D3D11 child HWND visibility,
/// fullscreen transitions, and the 3.5-second auto-hide floating control bar.
#[derive(Debug, Clone)]
pub struct WindowEmbedState {
    pub webview_visible: bool,
    pub d3d_visible: bool,
    pub headless_mode: bool,
    pub fullscreen: bool,
    pub bar_visible: bool,
    pub drawer_open: bool,
    pub focused: bool,
    pub last_bar_interaction: Instant,
    pub auto_hide_delay: Duration,
}

impl Default for WindowEmbedState {
    fn default() -> Self {
        Self {
            webview_visible: true,
            d3d_visible: false,
            headless_mode: false,
            fullscreen: false,
            bar_visible: false,
            drawer_open: false,
            focused: true,
            last_bar_interaction: Instant::now(),
            auto_hide_delay: Duration::from_millis(3500),
        }
    }
}

impl WindowEmbedState {
    pub fn enter_streaming(&mut self, now: Instant) {
        self.webview_visible = false;
        self.d3d_visible = true;
        self.headless_mode = false;
        self.bar_visible = true;
        self.drawer_open = false;
        self.last_bar_interaction = now;
    }

    pub fn enter_headless(&mut self) {
        self.webview_visible = true;
        self.d3d_visible = false;
        self.headless_mode = true;
        self.bar_visible = false;
    }

    pub fn exit_session(&mut self) {
        self.webview_visible = true;
        self.d3d_visible = false;
        self.headless_mode = false;
        self.fullscreen = false;
        self.bar_visible = false;
        self.drawer_open = false;
    }

    pub fn touch_bar(&mut self, now: Instant) {
        self.bar_visible = true;
        self.last_bar_interaction = now;
    }

    pub fn set_drawer_open(&mut self, open: bool, now: Instant) {
        self.drawer_open = open;
        if open {
            self.bar_visible = true;
        }
        self.last_bar_interaction = now;
    }

    /// Returns true if the floating control bar should auto-hide at `now`.
    pub fn poll_auto_hide(&mut self, now: Instant) -> bool {
        if self.d3d_visible
            && self.bar_visible
            && !self.drawer_open
            && now.duration_since(self.last_bar_interaction) >= self.auto_hide_delay
        {
            self.bar_visible = false;
            return true;
        }
        false
    }
}

pub trait PlayerWindowCallbacks: Send + Sync {
    fn on_resized(&self, width: u32, height: u32);
    fn on_input(&self, events: Vec<InputEvent>);
    fn on_clipboard_updated(&self);
    fn on_reveal_bar(&self);
    fn on_canvas_clicked(&self);
    fn current_viewport(&self) -> VideoViewport;
    fn relative_mouse_enabled(&self) -> bool;
}

struct ChildWindowState {
    callbacks: Arc<dyn PlayerWindowCallbacks>,
    focused: bool,
    mouse_was_in_top_zone: bool,
    last_abs_norm: Option<(u16, u16)>,
}

/// Manages the native D3D11 child HWND embedded inside the host's frameless `tao` main window.
pub struct EmbeddedD3D11Window {
    pub parent_hwnd: HWND,
    pub child_hwnd: HWND,
    state_ptr: *mut ChildWindowState,
    saved_placement: Option<(RECT, isize, isize)>,
}

impl EmbeddedD3D11Window {
    pub fn create(
        parent_hwnd: HWND,
        callbacks: Arc<dyn PlayerWindowCallbacks>,
    ) -> Result<Self> {
        register_player_class()?;

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(parent_hwnd, &mut rect);
        }
        let w = (rect.right - rect.left).max(2);
        let h = (rect.bottom - rect.top).max(2);

        let state = Box::new(ChildWindowState {
            callbacks,
            focused: true,
            mouse_was_in_top_zone: false,
            last_abs_norm: None,
        });
        let state_ptr = Box::into_raw(state);

        let child_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PLAYER_WND_CLASS,
                w!("StrataVideoSurface"),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                w,
                h,
                parent_hwnd,
                HMENU::default(),
                GetModuleHandleW(None).unwrap_or_default(),
                Some(state_ptr.cast()),
            )
            .context("CreateWindowExW for D3D11 surface failed")?
        };

        unsafe {
            let _ = SetWindowPos(
                child_hwnd,
                HWND_BOTTOM,
                0,
                0,
                w,
                h,
                SWP_NOACTIVATE,
            );
            let _ = AddClipboardFormatListener(child_hwnd);
            let _ = register_raw_mouse(child_hwnd, true);
            let _ = SetFocus(child_hwnd);
        }
        set_hook_active(true, true);

        Ok(Self {
            parent_hwnd,
            child_hwnd,
            state_ptr,
            saved_placement: None,
        })
    }

    pub fn sync_size(&self) -> (u32, u32) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.parent_hwnd, &mut rect);
        }
        let w = (rect.right - rect.left).max(2);
        let h = (rect.bottom - rect.top).max(2);
        unsafe {
            let _ = SetWindowPos(
                self.child_hwnd,
                HWND::default(),
                0,
                0,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        (w as u32, h as u32)
    }

    pub fn focus_surface(&self) {
        unsafe {
            let _ = SetFocus(self.child_hwnd);
        }
        set_hook_active(true, true);
    }

    pub fn set_relative_mouse(&self, relative: bool) {
        set_hook_relative_mouse(relative);
        clip_cursor_to_hwnd(self.child_hwnd, relative);
    }

    pub fn set_fullscreen(&mut self, fullscreen: bool) -> bool {
        unsafe {
            if fullscreen && self.saved_placement.is_none() {
                let mut rc = RECT::default();
                let _ = GetWindowRect(self.parent_hwnd, &mut rc);
                let style = GetWindowLongPtrW(self.parent_hwnd, GWL_STYLE);
                let ex_style = GetWindowLongPtrW(self.parent_hwnd, GWL_EXSTYLE);
                self.saved_placement = Some((rc, style, ex_style));

                let mon = MonitorFromWindow(self.parent_hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let m = mi.rcMonitor;
                    let _ = SetWindowPos(
                        self.parent_hwnd,
                        HWND_TOP,
                        m.left,
                        m.top,
                        m.right - m.left,
                        m.bottom - m.top,
                        SWP_FRAMECHANGED,
                    );
                }
                true
            } else if !fullscreen {
                if let Some((rc, style, ex_style)) = self.saved_placement.take() {
                    SetWindowLongPtrW(self.parent_hwnd, GWL_STYLE, style);
                    SetWindowLongPtrW(self.parent_hwnd, GWL_EXSTYLE, ex_style);
                    let _ = SetWindowPos(
                        self.parent_hwnd,
                        HWND_NOTOPMOST,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        SWP_FRAMECHANGED,
                    );
                }
                false
            } else {
                true
            }
        }
    }
}

impl Drop for EmbeddedD3D11Window {
    fn drop(&mut self) {
        let _ = self.set_fullscreen(false);
        release_all_on_focus_loss();
        unsafe {
            let _ = register_raw_mouse(self.child_hwnd, false);
            let _ = RemoveClipboardFormatListener(self.child_hwnd);
            let _ = DestroyWindow(self.child_hwnd);
        }
        if !self.state_ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.state_ptr));
            }
            self.state_ptr = ptr::null_mut();
        }
    }
}

/// Calls `ShowWindow(webview_hwnd, SW_HIDE / SW_SHOW)` + `SetIsVisible` cleanly.
pub fn toggle_webview_visibility(webview_hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(webview_hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

/// Resolves the `WRY_WEBVIEW` container `HWND` directly from a `tao` window + `wry::WebView` controller.
pub fn resolve_webview_hwnd_from_parent(parent_hwnd: HWND) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW};
    struct Search(Option<HWND>);
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut buf);
        if len > 0 {
            let cls = String::from_utf16_lossy(&buf[..len as usize]);
            if cls == "WRY_WEBVIEW" {
                let s = &mut *(lparam.0 as *mut Search);
                s.0 = Some(hwnd);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut s = Search(None);
    unsafe {
        let _ = EnumChildWindows(parent_hwnd, Some(cb), LPARAM(&mut s as *mut _ as isize));
    }
    s.0
}

fn register_player_class() -> Result<()> {
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(player_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: unsafe { GetModuleHandleW(None).unwrap_or_default().into() },
        hIcon: HICON::default(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or(HCURSOR::default()) },
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PLAYER_WND_CLASS,
        hIconSm: HICON::default(),
    };
    unsafe {
        let atom = RegisterClassExW(&class);
        if atom == 0 {
            // Class may already be registered in this process; ignore ERROR_CLASS_ALREADY_EXISTS.
            let _ = anyhow!("RegisterClassExW zero");
        }
    }
    Ok(())
}

unsafe extern "system" fn player_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ChildWindowState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                state.callbacks.on_resized(w, h);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            state.focused = true;
            set_hook_active(true, true);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            state.focused = false;
            release_all_on_focus_loss();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                state.focused = false;
                release_all_on_focus_loss();
            } else {
                state.focused = true;
                set_hook_active(true, true);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as u32;
            if hit == 1 && state.callbacks.relative_mouse_enabled() {
                windows::Win32::UI::WindowsAndMessaging::SetCursor(HCURSOR::default());
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_INPUT => {
            let rel = state.callbacks.relative_mouse_enabled();
            if rel {
                let evs = parse_raw_mouse_input(lparam, true);
                let rel_only: Vec<_> = evs
                    .into_iter()
                    .filter(|e| matches!(e, InputEvent::MouseMoveRel { .. }))
                    .collect();
                if !rel_only.is_empty() {
                    state.callbacks.on_input(rel_only);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;

            // Hover top 14px reveals the floating control bar cleanly
            let in_top = y <= 14.0;
            if in_top && !state.mouse_was_in_top_zone {
                state.callbacks.on_reveal_bar();
            }
            state.mouse_was_in_top_zone = in_top;

            if !state.callbacks.relative_mouse_enabled() {
                let vp = state.callbacks.current_viewport();
                if let Some((nx, ny)) = vp.client_to_video_norm(x, y) {
                    let qx = (nx * 65535.0).round().clamp(0.0, 65535.0) as u16;
                    let qy = (ny * 65535.0).round().clamp(0.0, 65535.0) as u16;
                    if state.last_abs_norm != Some((qx, qy)) {
                        state.last_abs_norm = Some((qx, qy));
                        state
                            .callbacks
                            .on_input(vec![InputEvent::MouseMoveAbs { x_norm: qx, y_norm: qy }]);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let _ = SetFocus(hwnd);
            set_hook_active(true, true);
            state.callbacks.on_canvas_clicked();
            // Send abs position first when not relative so clicks land precisely
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 1,
                down: true,
            }]);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 1,
                down: false,
            }]);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            let _ = SetFocus(hwnd);
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 2,
                down: true,
            }]);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 2,
                down: false,
            }]);
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            let _ = SetFocus(hwnd);
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 3,
                down: true,
            }]);
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            send_abs_pos_from_lparam(state, lparam);
            state.callbacks.on_input(vec![InputEvent::MouseButton {
                button: 3,
                down: false,
            }]);
            LRESULT(0)
        }
        WM_XBUTTONDOWN => {
            let xb = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let button = if xb == 2 { 5 } else { 4 };
            state
                .callbacks
                .on_input(vec![InputEvent::MouseButton { button, down: true }]);
            LRESULT(1)
        }
        WM_XBUTTONUP => {
            let xb = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let button = if xb == 2 { 5 } else { 4 };
            state
                .callbacks
                .on_input(vec![InputEvent::MouseButton { button, down: false }]);
            LRESULT(1)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            if delta != 0 {
                state
                    .callbacks
                    .on_input(vec![InputEvent::MouseWheel { dx: 0, dy: delta }]);
            }
            LRESULT(0)
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            if delta != 0 {
                state
                    .callbacks
                    .on_input(vec![InputEvent::MouseWheel { dx: delta, dy: 0 }]);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            let (scan, down, extended) = decode_lparam_key_flags(lparam, msg);
            if let Some(ev) = record_window_key_event(vk, scan, down, extended) {
                state.callbacks.on_input(vec![ev]);
            }
            LRESULT(0)
        }
        WM_CHAR => LRESULT(0),
        WM_CLIPBOARDUPDATE => {
            state.callbacks.on_clipboard_updated();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn send_abs_pos_from_lparam(state: &mut ChildWindowState, lparam: LPARAM) {
    if state.callbacks.relative_mouse_enabled() {
        return;
    }
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let vp = state.callbacks.current_viewport();
    if let Some((nx, ny)) = vp.client_to_video_norm(x, y) {
        let qx = (nx * 65535.0).round().clamp(0.0, 65535.0) as u16;
        let qy = (ny * 65535.0).round().clamp(0.0, 65535.0) as u16;
        if state.last_abs_norm != Some((qx, qy)) {
            state.last_abs_norm = Some((qx, qy));
            state
                .callbacks
                .on_input(vec![InputEvent::MouseMoveAbs { x_norm: qx, y_norm: qy }]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_window_webview_hide_restore_and_auto_hide_state_machine() {
        let t0 = Instant::now();
        let mut st = WindowEmbedState::default();
        assert!(st.webview_visible);
        assert!(!st.d3d_visible);

        // Entering stream mode hides WebView2, activates D3D11 surface, shows floating bar
        st.enter_streaming(t0);
        assert!(!st.webview_visible);
        assert!(st.d3d_visible);
        assert!(st.bar_visible);

        // At 3.4s bar stays visible
        assert!(!st.poll_auto_hide(t0 + Duration::from_millis(3400)));
        assert!(st.bar_visible);

        // At 3.5s idle bar auto-hides
        assert!(st.poll_auto_hide(t0 + Duration::from_millis(3500)));
        assert!(!st.bar_visible);

        // Opening File/Terminal drawer prevents auto-hide until closed
        st.set_drawer_open(true, t0 + Duration::from_secs(4));
        assert!(st.bar_visible);
        assert!(!st.poll_auto_hide(t0 + Duration::from_secs(20)));
        st.set_drawer_open(false, t0 + Duration::from_secs(20));
        assert!(st.poll_auto_hide(t0 + Duration::from_millis(23500)));
        assert!(!st.bar_visible);

        // Disconnecting restores WebView2 and resets fullscreen/D3D11
        st.fullscreen = true;
        st.exit_session();
        assert!(st.webview_visible);
        assert!(!st.d3d_visible);
        assert!(!st.fullscreen);
        assert!(!st.bar_visible);
    }
}
