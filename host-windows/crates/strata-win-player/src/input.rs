//! Native Win32 input capture (`WM_INPUT` raw mouse + desktop absolute mouse),
//! focused/fullscreen `WH_KEYBOARD_LL` system-hotkey passthrough, emergency release
//! (`Ctrl+Alt+Shift+Backspace`), focus-loss full-key-release, and bidirectional clipboard sync.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, Context, Result};
use image::{ColorType, ImageEncoder, ImageFormat};
use lumadesk_proto::media::InputEvent;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_ESCAPE, VK_F4, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT, VK_TAB,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, ClipCursor, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const CF_UNICODETEXT_ID: u32 = 13;
const CF_DIB_ID: u32 = 8;

/// Normalized state machine shared between `WH_KEYBOARD_LL`, `WndProc`, and unit tests.
#[derive(Debug, Default)]
pub struct KeyboardStateMachine {
    pub active: bool,
    pub capture_system_keys: bool,
    pub relative_mouse: bool,
    pressed: BTreeMap<u16, (u16, bool)>,
    swallowed_on_down: BTreeSet<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAction {
    PassThrough,
    SwallowAndSend(Vec<InputEvent>),
    EmergencyRelease { events: Vec<InputEvent> },
}

impl KeyboardStateMachine {
    pub fn set_active(&mut self, active: bool, capture_system_keys: bool) {
        self.active = active;
        self.capture_system_keys = capture_system_keys;
    }

    pub fn is_ctrl_held(&self) -> bool {
        self.pressed.contains_key(&(VK_CONTROL.0))
            || self.pressed.contains_key(&(VK_LCONTROL.0))
            || self.pressed.contains_key(&(VK_RCONTROL.0))
    }

    pub fn is_alt_held(&self) -> bool {
        self.pressed.contains_key(&(VK_MENU.0))
            || self.pressed.contains_key(&(VK_LMENU.0))
            || self.pressed.contains_key(&(VK_RMENU.0))
    }

    pub fn is_shift_held(&self) -> bool {
        self.pressed.contains_key(&(VK_SHIFT.0))
            || self.pressed.contains_key(&(VK_LSHIFT.0))
            || self.pressed.contains_key(&(VK_RSHIFT.0))
    }

    pub fn held_key_count(&self) -> usize {
        self.pressed.len()
    }

    /// Evaluates a low-level keyboard hook event (`KBDLLHOOKSTRUCT` equivalent).
    pub fn handle_ll_key(&mut self, vk: u16, scan: u16, flags: u32) -> HookAction {
        if (flags & LLKHF_INJECTED.0) != 0 {
            return HookAction::PassThrough;
        }
        let down = (flags & LLKHF_UP.0) == 0;
        let extended = (flags & LLKHF_EXTENDED.0) != 0;

        // Emergency release hotkey: Ctrl + Alt + Shift + Backspace
        if down && vk == VK_BACK.0 && self.is_ctrl_held() && self.is_alt_held() && self.is_shift_held() {
            let events = self.release_all_internal();
            self.active = false;
            self.relative_mouse = false;
            return HookAction::EmergencyRelease { events };
        }

        if !self.active {
            if !down {
                self.pressed.remove(&vk);
                self.swallowed_on_down.remove(&vk);
            }
            return HookAction::PassThrough;
        }

        // Update tracked modifiers immediately so combo checks (Alt+Tab, Ctrl+Shift+Esc) match accurately.
        if down {
            self.pressed.insert(vk, (scan, extended));
        } else {
            self.pressed.remove(&vk);
        }

        if !down && self.swallowed_on_down.remove(&vk) {
            return HookAction::SwallowAndSend(vec![InputEvent::KeyEvent {
                vk,
                scancode: scan,
                down: false,
                extended,
            }]);
        }

        let is_system_combo = self.capture_system_keys
            && down
            && (vk == VK_LWIN.0
                || vk == VK_RWIN.0
                || vk == VK_SNAPSHOT.0
                || (vk == VK_TAB.0 && self.is_alt_held())
                || (vk == VK_ESCAPE.0 && self.is_alt_held())
                || (vk == VK_ESCAPE.0 && self.is_ctrl_held() && self.is_shift_held())
                || (vk == VK_F4.0 && self.is_alt_held()));

        if is_system_combo {
            self.swallowed_on_down.insert(vk);
            return HookAction::SwallowAndSend(vec![InputEvent::KeyEvent {
                vk,
                scancode: scan,
                down: true,
                extended,
            }]);
        }

        // Regular key event passed to WndProc (`WM_KEYDOWN`/`WM_KEYUP`), which tracks & forwards it.
        HookAction::PassThrough
    }

    /// Evaluates a standard `WM_KEYDOWN`/`WM_SYSKEYDOWN`/`WM_KEYUP`/`WM_SYSKEYUP` message.
    pub fn handle_window_key(
        &mut self,
        vk: u16,
        scan: u16,
        down: bool,
        extended: bool,
    ) -> Option<InputEvent> {
        if !self.active {
            return None;
        }
        if down {
            self.pressed.insert(vk, (scan, extended));
        } else {
            self.pressed.remove(&vk);
        }
        Some(InputEvent::KeyEvent {
            vk,
            scancode: scan,
            down,
            extended,
        })
    }

    /// Releases every tracked pressed key (focus loss or emergency exit).
    pub fn on_focus_lost(&mut self) -> Vec<InputEvent> {
        self.active = false;
        self.relative_mouse = false;
        self.release_all_internal()
    }

    fn release_all_internal(&mut self) -> Vec<InputEvent> {
        let mut events = Vec::with_capacity(self.pressed.len());
        let held = std::mem::take(&mut self.pressed);
        self.swallowed_on_down.clear();
        for (vk, (scancode, extended)) in held {
            events.push(InputEvent::KeyEvent {
                vk,
                scancode,
                down: false,
                extended,
            });
        }
        events
    }
}

pub trait InputSink: Send + Sync {
    fn on_input_events(&self, events: Vec<InputEvent>);
    fn on_emergency_release(&self);
    fn on_focus_lost_release(&self, events: Vec<InputEvent>);
}

struct HookContext {
    state: Mutex<KeyboardStateMachine>,
    sink: Mutex<Option<Arc<dyn InputSink>>>,
}

fn global_hook_ctx() -> &'static HookContext {
    static CTX: OnceLock<HookContext> = OnceLock::new();
    CTX.get_or_init(|| HookContext {
        state: Mutex::new(KeyboardStateMachine::default()),
        sink: Mutex::new(None),
    })
}

pub fn set_hook_sink(sink: Option<Arc<dyn InputSink>>) {
    *global_hook_ctx().sink.lock().unwrap() = sink;
}

pub fn set_hook_active(active: bool, capture_system_keys: bool) {
    global_hook_ctx()
        .state
        .lock()
        .unwrap()
        .set_active(active, capture_system_keys);
}

pub fn set_hook_relative_mouse(relative: bool) {
    global_hook_ctx().state.lock().unwrap().relative_mouse = relative;
}

pub fn record_window_key_event(vk: u16, scan: u16, down: bool, extended: bool) -> Option<InputEvent> {
    global_hook_ctx()
        .state
        .lock()
        .unwrap()
        .handle_window_key(vk, scan, down, extended)
}

pub fn release_all_on_focus_loss() {
    let events = global_hook_ctx().state.lock().unwrap().on_focus_lost();
    unsafe {
        let _ = ClipCursor(None);
    }
    if let Some(sink) = global_hook_ctx().sink.lock().unwrap().clone() {
        sink.on_focus_lost_release(events);
    }
}

pub struct LowLevelKeyboardHook {
    hook: HHOOK,
}

impl LowLevelKeyboardHook {
    pub fn install() -> Result<Self> {
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
            .context("SetWindowsHookExW(WH_KEYBOARD_LL) failed")?;
        Ok(Self { hook })
    }
}

impl Drop for LowLevelKeyboardHook {
    fn drop(&mut self) {
        if !self.hook.is_invalid() {
            unsafe {
                let _ = UnhookWindowsHookEx(self.hook);
            }
        }
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let mut flags = kb.flags.0;
        if msg == WM_KEYUP || msg == WM_SYSKEYUP {
            flags |= LLKHF_UP.0;
        }

        let decision = {
            let mut sm = global_hook_ctx().state.lock().unwrap();
            sm.handle_ll_key(kb.vkCode as u16, kb.scanCode as u16, flags)
        };

        match decision {
            HookAction::PassThrough => {}
            HookAction::SwallowAndSend(events) => {
                if let Some(sink) = global_hook_ctx().sink.lock().unwrap().clone() {
                    sink.on_input_events(events);
                }
                return LRESULT(1);
            }
            HookAction::EmergencyRelease { events } => {
                let _ = ClipCursor(None);
                if let Some(sink) = global_hook_ctx().sink.lock().unwrap().clone() {
                    sink.on_focus_lost_release(events);
                    sink.on_emergency_release();
                }
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub fn register_raw_mouse(hwnd: HWND, enable: bool) -> Result<()> {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: if enable { Default::default() } else { RIDEV_REMOVE },
        hwndTarget: if enable { hwnd } else { HWND::default() },
    };
    unsafe {
        RegisterRawInputDevices(&[rid], size_of::<RAWINPUTDEVICE>() as u32)
            .context("RegisterRawInputDevices(Mouse) failed")?;
    }
    Ok(())
}

pub fn clip_cursor_to_hwnd(hwnd: HWND, clip: bool) {
    unsafe {
        if !clip {
            let _ = ClipCursor(None);
            return;
        }
        let mut rect = RECT::default();
        if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).is_ok() {
            let cx = (rect.left + rect.right) / 2;
            let cy = (rect.top + rect.bottom) / 2;
            let confine = RECT {
                left: (cx - 1).max(rect.left),
                top: (cy - 1).max(rect.top),
                right: (cx + 1).min(rect.right),
                bottom: (cy + 1).min(rect.bottom),
            };
            let _ = ClipCursor(Some(&confine));
        }
    }
}

/// Decodes a `WM_INPUT` raw mouse packet into `MouseMoveRel` / `MouseButton` / `MouseWheel` events.
pub fn parse_raw_mouse_input(lparam: LPARAM, relative_mouse: bool) -> Vec<InputEvent> {
    let mut size = 0u32;
    let header_sz = size_of::<RAWINPUTHEADER>() as u32;
    unsafe {
        let r = GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            None,
            &mut size,
            header_sz,
        );
        if r != 0 || size == 0 || size > 4096 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        if GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(buf.as_mut_ptr().cast()),
            &mut size,
            header_sz,
        ) == u32::MAX
        {
            return Vec::new();
        }
        let raw = &*(buf.as_ptr() as *const RAWINPUT);
        if raw.header.dwType != RIM_TYPEMOUSE.0 {
            return Vec::new();
        }
        let mouse = raw.data.mouse;
        let mut out = Vec::new();
        if relative_mouse
            && (mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0) == 0
            && (mouse.lLastX != 0 || mouse.lLastY != 0)
        {
            out.push(InputEvent::MouseMoveRel {
                dx: mouse.lLastX.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                dy: mouse.lLastY.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            });
        }
        let btn = mouse.Anonymous.Anonymous.usButtonFlags;
        if (btn & 0x0001) != 0 {
            out.push(InputEvent::MouseButton { button: 0, down: true });
        }
        if (btn & 0x0002) != 0 {
            out.push(InputEvent::MouseButton { button: 0, down: false });
        }
        if (btn & 0x0004) != 0 {
            out.push(InputEvent::MouseButton { button: 1, down: true });
        }
        if (btn & 0x0008) != 0 {
            out.push(InputEvent::MouseButton { button: 1, down: false });
        }
        if (btn & 0x0010) != 0 {
            out.push(InputEvent::MouseButton { button: 2, down: true });
        }
        if (btn & 0x0020) != 0 {
            out.push(InputEvent::MouseButton { button: 2, down: false });
        }
        if (btn & 0x0040) != 0 {
            out.push(InputEvent::MouseButton { button: 3, down: true });
        }
        if (btn & 0x0080) != 0 {
            out.push(InputEvent::MouseButton { button: 3, down: false });
        }
        if (btn & 0x0100) != 0 {
            out.push(InputEvent::MouseButton { button: 4, down: true });
        }
        if (btn & 0x0200) != 0 {
            out.push(InputEvent::MouseButton { button: 4, down: false });
        }
        if (btn & 0x0400) != 0 {
            let delta = mouse.Anonymous.Anonymous.usButtonData as i16;
            if delta != 0 {
                out.push(InputEvent::MouseWheel { dx: 0, dy: delta });
            }
        }
        if (btn & 0x0800) != 0 {
            let delta = mouse.Anonymous.Anonymous.usButtonData as i16;
            if delta != 0 {
                out.push(InputEvent::MouseWheel { dx: delta, dy: 0 });
            }
        }
        out
    }
}

pub fn decode_lparam_key_flags(lparam: LPARAM, msg: u32) -> (u16, bool, bool) {
    let bits = lparam.0 as u32;
    let scan = ((bits >> 16) & 0xFF) as u16;
    let extended = (bits & (1 << 24)) != 0;
    let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
    (scan, down, extended)
}

/// Reads current Win32 clipboard sequence number.
pub fn clipboard_seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub enum ClipboardContent {
    Text(String),
    PngImage(Vec<u8>),
}

/// Reads either Unicode text or DIB image (encoded as PNG) from the Windows clipboard.
pub fn read_win32_clipboard() -> Option<ClipboardContent> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _g = Guard;

        if IsClipboardFormatAvailable(CF_UNICODETEXT_ID).is_ok() {
            if let Ok(handle) = GetClipboardData(CF_UNICODETEXT_ID) {
                let hmem = HGLOBAL(handle.0);
                let ptr_u16 = GlobalLock(hmem) as *const u16;
                if !ptr_u16.is_null() {
                    let mut len = 0usize;
                    while len < 512 * 1024 && *ptr_u16.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(ptr_u16, len);
                    let text = String::from_utf16_lossy(slice);
                    let _ = GlobalUnlock(hmem);
                    if !text.is_empty() {
                        return Some(ClipboardContent::Text(text));
                    }
                }
            }
        }

        if IsClipboardFormatAvailable(CF_DIB_ID).is_ok() {
            if let Ok(handle) = GetClipboardData(CF_DIB_ID) {
                let hmem = HGLOBAL(handle.0);
                let size = windows::Win32::System::Memory::GlobalSize(hmem);
                let ptr_bytes = GlobalLock(hmem) as *const u8;
                if !ptr_bytes.is_null() && size > size_of::<BITMAPINFOHEADER>() && size <= 32 * 1024 * 1024 {
                    let dib = std::slice::from_raw_parts(ptr_bytes, size);
                    let png = dib_to_png(dib);
                    let _ = GlobalUnlock(hmem);
                    if let Ok(png_bytes) = png {
                        return Some(ClipboardContent::PngImage(png_bytes));
                    }
                } else if !ptr_bytes.is_null() {
                    let _ = GlobalUnlock(hmem);
                }
            }
        }
        None
    }
}

pub fn write_win32_clipboard_text(text: &str) -> Result<u32> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * 2;
    unsafe {
        OpenClipboard(None).context("OpenClipboard failed")?;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _g = Guard;
        EmptyClipboard()?;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)?;
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT_ID, HANDLE(hmem.0))?;
        Ok(GetClipboardSequenceNumber())
    }
}

pub fn write_win32_clipboard_png(png_bytes: &[u8]) -> Result<u32> {
    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .context("Decode incoming clipboard PNG")?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32, // bottom-up DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: w * h * 4,
        ..Default::default()
    };
    let total = size_of::<BITMAPINFOHEADER>() + (w as usize) * (h as usize) * 4;
    unsafe {
        OpenClipboard(None).context("OpenClipboard failed")?;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _g = Guard;
        EmptyClipboard()?;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total)?;
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        ptr::copy_nonoverlapping(&header as *const _ as *const u8, dst, size_of::<BITMAPINFOHEADER>());
        let pixels = dst.add(size_of::<BITMAPINFOHEADER>());
        let raw = img.as_raw();
        for row in 0..h as usize {
            let src_row = (h as usize - 1 - row) * (w as usize) * 4;
            let dst_row = row * (w as usize) * 4;
            for x in 0..w as usize {
                let si = src_row + x * 4;
                let di = dst_row + x * 4;
                *pixels.add(di) = raw[si + 2];     // B
                *pixels.add(di + 1) = raw[si + 1]; // G
                *pixels.add(di + 2) = raw[si];     // R
                *pixels.add(di + 3) = raw[si + 3]; // A
            }
        }
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_DIB_ID, HANDLE(hmem.0))?;
        Ok(GetClipboardSequenceNumber())
    }
}

fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    if dib.len() < size_of::<BITMAPINFOHEADER>() {
        return Err(anyhow!("DIB too small"));
    }
    let hdr: BITMAPINFOHEADER = unsafe { ptr::read_unaligned(dib.as_ptr().cast()) };
    if hdr.biSize < 40 || hdr.biWidth <= 0 || hdr.biHeight == 0 || !matches!(hdr.biBitCount, 24 | 32) {
        return Err(anyhow!("Unsupported DIB format ({}bpp)", hdr.biBitCount));
    }
    let w = hdr.biWidth as u32;
    let h = hdr.biHeight.unsigned_abs();
    if w > 4096 || h > 4096 {
        return Err(anyhow!("Clipboard image too large"));
    }
    let top_down = hdr.biHeight < 0;
    let bpp = (hdr.biBitCount / 8) as usize;
    let row_stride = ((w as usize * bpp) + 3) & !3;
    let data = &dib[hdr.biSize as usize..];
    if data.len() < row_stride * (h as usize) {
        return Err(anyhow!("DIB pixels truncated"));
    }
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h as usize {
        let src_y = if top_down { y } else { h as usize - 1 - y };
        let src_row = &data[src_y * row_stride..];
        let dst_row = &mut rgba[y * (w as usize) * 4..];
        for x in 0..w as usize {
            let si = x * bpp;
            let di = x * 4;
            dst_row[di] = src_row[si + 2];
            dst_row[di + 1] = src_row[si + 1];
            dst_row[di + 2] = src_row[si];
            dst_row[di + 3] = if bpp == 4 { src_row[si + 3] } else { 255 };
        }
    }
    let mut out = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(Cursor::new(&mut out));
    enc.write_image(&rgba, w, h, ColorType::Rgba8.into())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_release_releases_all_held_keys_and_swallows_backspace() {
        let mut sm = KeyboardStateMachine::default();
        sm.set_active(true, true);
        sm.relative_mouse = true;

        assert_eq!(sm.handle_ll_key(VK_LCONTROL.0, 0x1D, 0), HookAction::PassThrough);
        assert_eq!(sm.handle_ll_key(VK_LMENU.0, 0x38, 0), HookAction::PassThrough);
        assert_eq!(sm.handle_ll_key(VK_LSHIFT.0, 0x2A, 0), HookAction::PassThrough);
        assert_eq!(sm.handle_window_key(0x57 /* 'W' */, 0x11, true, false).is_some(), true);
        assert_eq!(sm.held_key_count(), 4);

        let decision = sm.handle_ll_key(VK_BACK.0, 0x0E, 0);
        match decision {
            HookAction::EmergencyRelease { events } => {
                assert!(!sm.active);
                assert!(!sm.relative_mouse);
                assert_eq!(sm.held_key_count(), 0);
                // Released W, LShift, LMenu, LControl
                assert_eq!(events.len(), 4);
                assert!(events.iter().all(|e| matches!(e, InputEvent::KeyEvent { down: false, .. })));
            }
            other => panic!("expected EmergencyRelease, got {other:?}"),
        }
    }

    #[test]
    fn focus_loss_releases_every_held_key_and_swallows_sys_combos_only_when_focused() {
        let mut sm = KeyboardStateMachine::default();
        sm.set_active(true, true);

        // Win key swallowed & sent remotely
        match sm.handle_ll_key(VK_LWIN.0, 0x5B, LLKHF_EXTENDED.0) {
            HookAction::SwallowAndSend(ev) => {
                assert_eq!(ev.len(), 1);
                assert!(matches!(ev[0], InputEvent::KeyEvent { vk, down: true, extended: true, .. } if vk == VK_LWIN.0));
            }
            other => panic!("expected SwallowAndSend for Win, got {other:?}"),
        }
        // PrintScreen swallowed & sent remotely
        assert!(matches!(
            sm.handle_ll_key(VK_SNAPSHOT.0, 0x37, LLKHF_EXTENDED.0),
            HookAction::SwallowAndSend(_)
        ));
        // Hold 'A'
        assert!(sm.handle_window_key(0x41, 0x1E, true, false).is_some());
        assert_eq!(sm.held_key_count(), 3);

        // Focus lost -> emits release for all held keys and stops capturing
        let lost = sm.on_focus_lost();
        assert!(!sm.active);
        assert_eq!(sm.held_key_count(), 0);
        assert_eq!(lost.len(), 3);
        assert!(lost.iter().all(|e| matches!(e, InputEvent::KeyEvent { down: false, .. })));

        // While unfocused, Win key passes cleanly to local OS
        assert_eq!(
            sm.handle_ll_key(VK_LWIN.0, 0x5B, LLKHF_EXTENDED.0),
            HookAction::PassThrough
        );
    }
}
