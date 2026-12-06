//! Windows input injection (Mouse abs/rel, buttons, smooth wheel, scancode keyboard,
//! non-clipboard KEYEVENTF_UNICODE UTF-16 text injection, CapsLock/NumLock sync,
//! Game Mode auto-EN IME switch, clipboard, and lock screen).
//! Tracks held keys & buttons so disconnecting never leaves a key stuck down.

pub mod gamepad;

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use lumadesk_proto::media::InputEvent;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::UI::Input::Ime::{ImmGetDefaultIMEWnd, IMC_SETCONVERSIONMODE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CAPITAL,
    VK_NUMLOCK,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
    POINTER_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, PostMessageW, PT_TOUCH, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_IME_CONTROL,
};

const TOUCH_FEEDBACK_DEFAULT: u32 = 0x1;
const TOUCH_FLAG_NONE: u32 = 0x0;
const TOUCH_MASK_CONTACTAREA: u32 = 0x1;
const TOUCH_MASK_ORIENTATION: u32 = 0x2;
const TOUCH_MASK_PRESSURE: u32 = 0x4;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 4 * 1024 * 1024;

pub struct InputInjector {
    display_rect: RECT,
    held_keys: HashSet<(u16, u16, bool)>,
    held_buttons: HashSet<u8>,
    touch_initialized: bool,
    active_touches: HashMap<u32, (i32, i32)>,
}

impl InputInjector {
    pub fn new(display_rect: RECT) -> Self {
        Self {
            display_rect,
            held_keys: HashSet::new(),
            held_buttons: HashSet::new(),
            touch_initialized: false,
            active_touches: HashMap::new(),
        }
    }

    pub fn set_display_rect(&mut self, rect: RECT) {
        self.display_rect = rect;
    }

    pub fn apply_events(&mut self, events: &[InputEvent]) {
        for ev in events {
            self.apply_event(ev);
        }
    }

    pub fn apply_event(&mut self, event: &InputEvent) {
        match event {
            InputEvent::MouseMoveAbs { x_norm, y_norm } => {
                self.inject_mouse_abs(*x_norm, *y_norm);
            }
            InputEvent::MouseMoveRel { dx, dy } => {
                self.inject_mouse_rel(*dx, *dy);
            }
            InputEvent::MouseButton { button, down } => {
                if *down {
                    self.held_buttons.insert(*button);
                } else {
                    self.held_buttons.remove(button);
                }
                self.inject_mouse_button(*button, *down);
            }
            InputEvent::MouseWheel { dx, dy } => {
                self.inject_mouse_wheel(*dx, *dy);
            }
            InputEvent::KeyEvent {
                vk,
                scancode,
                down,
                extended,
            } => {
                let key_id = (*vk, *scancode, *extended);
                if *down {
                    self.held_keys.insert(key_id);
                } else {
                    self.held_keys.remove(&key_id);
                }
                self.inject_key(*vk, *scancode, *down, *extended);
            }
            InputEvent::UnicodeText { text } => {
                self.inject_unicode_text(text);
            }
            InputEvent::LockStateSync {
                caps_lock,
                num_lock,
            } => {
                self.sync_lock_state(VK_CAPITAL.0, *caps_lock);
                self.sync_lock_state(VK_NUMLOCK.0, *num_lock);
            }
            InputEvent::GamepadState { .. } => {
                // Handled by optional ViGEmBus bridge in M7
            }
            InputEvent::TouchContact {
                id,
                phase,
                x_norm,
                y_norm,
            } => {
                self.inject_touch_contact(*id, *phase, *x_norm, *y_norm);
            }
        }
    }

    /// Safely releases all held keys, mouse buttons & multi-touch contacts when client disconnects or times out.
    pub fn release_all(&mut self) {
        let keys: Vec<_> = self.held_keys.drain().collect();
        for (vk, sc, ext) in keys {
            self.inject_key(vk, sc, false, ext);
        }
        let buttons: Vec<_> = self.held_buttons.drain().collect();
        for b in buttons {
            self.inject_mouse_button(b, false);
        }
        if !self.active_touches.is_empty() {
            let mut contacts = Vec::with_capacity(self.active_touches.len());
            for (id, (px, py)) in self.active_touches.drain() {
                contacts.push(Self::make_touch_info(id, px, py, POINTER_FLAG_UP | POINTER_FLAG_CANCELED));
            }
            unsafe {
                let _ = InjectTouchInput(&contacts);
            }
        }
    }

    fn make_touch_info(
        id: u32,
        px: i32,
        py: i32,
        flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
    ) -> POINTER_TOUCH_INFO {
        let mut info = POINTER_TOUCH_INFO::default();
        info.pointerInfo = POINTER_INFO {
            pointerType: PT_TOUCH,
            pointerId: id,
            pointerFlags: flags,
            ptPixelLocation: POINT { x: px, y: py },
            ..Default::default()
        };
        info.touchFlags = TOUCH_FLAG_NONE;
        info.touchMask = TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE;
        info.rcContact = RECT {
            left: (px - 2).max(0),
            top: (py - 2).max(0),
            right: px + 2,
            bottom: py + 2,
        };
        info.orientation = 90;
        // Win32 POINTER_TOUCH_INFO.pressure MUST be in [0, 1024]; values > 1024 fail with ERROR_INVALID_PARAMETER.
        info.pressure = 512;
        info
    }

    fn inject_touch_contact(&mut self, id: u32, phase: u8, x_norm: u16, y_norm: u16) {
        if !self.touch_initialized {
            unsafe {
                if InitializeTouchInjection(
                    10,
                    windows::Win32::UI::Input::Pointer::TOUCH_FEEDBACK_MODE(TOUCH_FEEDBACK_DEFAULT),
                )
                .is_ok()
                {
                    self.touch_initialized = true;
                } else {
                    return;
                }
            }
        }
        let mon_w = (self.display_rect.right - self.display_rect.left - 1).max(1) as f64;
        let mon_h = (self.display_rect.bottom - self.display_rect.top - 1).max(1) as f64;
        let px = (self.display_rect.left as f64 + (x_norm as f64 / 65535.0) * mon_w).round() as i32;
        let py = (self.display_rect.top as f64 + (y_norm as f64 / 65535.0) * mon_h).round() as i32;

        let mut frame = Vec::with_capacity(self.active_touches.len() + 1);
        for (&other_id, &(ox, oy)) in &self.active_touches {
            if other_id != id {
                frame.push(Self::make_touch_info(
                    other_id,
                    ox,
                    oy,
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                ));
            }
        }

        match phase {
            0 => {
                if self.active_touches.len() >= 10 && !self.active_touches.contains_key(&id) {
                    return;
                }
                let flags = if self.active_touches.contains_key(&id) {
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                } else {
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                };
                self.active_touches.insert(id, (px, py));
                frame.push(Self::make_touch_info(id, px, py, flags));
            }
            1 => {
                if !self.active_touches.contains_key(&id) {
                    if self.active_touches.len() >= 10 {
                        return;
                    }
                    self.active_touches.insert(id, (px, py));
                    frame.push(Self::make_touch_info(
                        id,
                        px,
                        py,
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    ));
                } else {
                    self.active_touches.insert(id, (px, py));
                    frame.push(Self::make_touch_info(
                        id,
                        px,
                        py,
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    ));
                }
            }
            2 | 3 => {
                if self.active_touches.remove(&id).is_none() {
                    return;
                }
                let flags = if phase == 3 {
                    POINTER_FLAG_UP | POINTER_FLAG_CANCELED
                } else {
                    POINTER_FLAG_UP
                };
                frame.push(Self::make_touch_info(id, px, py, flags));
            }
            _ => return,
        }

        if !frame.is_empty() {
            unsafe {
                if let Err(err) = InjectTouchInput(&frame) {
                    tracing::warn!("InjectTouchInput failed ({} contacts): {err}", frame.len());
                }
            }
        }
    }

    /// Exact sub-pixel multi-monitor negative-coordinate virtual desktop mapping (V5 Spec 4.3).
    fn inject_mouse_abs(&self, x_norm: u16, y_norm: u16) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = (GetSystemMetrics(SM_CXVIRTUALSCREEN) - 1).max(1);
            let vh = (GetSystemMetrics(SM_CYVIRTUALSCREEN) - 1).max(1);

            let mon_w = (self.display_rect.right - self.display_rect.left - 1).max(1) as f64;
            let mon_h = (self.display_rect.bottom - self.display_rect.top - 1).max(1) as f64;

            let target_x = self.display_rect.left as f64 + (x_norm as f64 / 65535.0) * mon_w;
            let target_y = self.display_rect.top as f64 + (y_norm as f64 / 65535.0) * mon_h;

            let abs_x = (((target_x - vx as f64) * 65535.0) / vw as f64)
                .round()
                .clamp(0.0, 65535.0) as i32;
            let abs_y = (((target_y - vy as f64) * 65535.0) / vh as f64)
                .round()
                .clamp(0.0, 65535.0) as i32;

            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: abs_x,
                        dy: abs_y,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn inject_mouse_rel(&self, dx: i16, dy: i16) {
        unsafe {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: dx as i32,
                        dy: dy as i32,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn inject_mouse_button(&self, button: u8, down: bool) {
        let (flags, data): (MOUSE_EVENT_FLAGS, u32) = match (button, down) {
            (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (1, false) => (MOUSEEVENTF_LEFTUP, 0),
            (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (4, true) => (MOUSEEVENTF_XDOWN, 1),
            (4, false) => (MOUSEEVENTF_XUP, 1),
            (5, true) => (MOUSEEVENTF_XDOWN, 2),
            (5, false) => (MOUSEEVENTF_XUP, 2),
            _ => return,
        };
        unsafe {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: data,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn inject_mouse_wheel(&self, dx: i16, dy: i16) {
        unsafe {
            if dy != 0 {
                let input = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: dy as i32 as u32,
                            dwFlags: MOUSEEVENTF_WHEEL,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
            if dx != 0 {
                let input = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: dx as i32 as u32,
                            dwFlags: MOUSEEVENTF_HWHEEL,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    fn inject_key(&self, vk: u16, scancode: u16, down: bool, extended: bool) {
        unsafe {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            let mut use_vk = VIRTUAL_KEY(vk);
            let mut use_scan = scancode;

            if scancode != 0 {
                flags |= KEYEVENTF_SCANCODE;
                use_vk = VIRTUAL_KEY(0);
            } else {
                use_scan = 0;
            }
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }

            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: use_vk,
                        wScan: use_scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Direct UTF-16 `KEYEVENTF_UNICODE` injection (supports CJK + Emoji surrogate pairs;
    /// NEVER overwrites the user's Windows clipboard!).
    fn inject_unicode_text(&self, text: &str) {
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() {
            return;
        }
        let mut inputs = Vec::with_capacity(units.len() * 2);
        for &code_unit in &units {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn sync_lock_state(&self, vk: u16, desired_on: bool) {
        unsafe {
            let current_on = (GetKeyState(vk as i32) & 0x0001) != 0;
            if current_on != desired_on {
                self.inject_key(vk, 0, true, false);
                self.inject_key(vk, 0, false, false);
            }
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// Switches the foreground Windows application's IME to English alphanumeric mode so
/// WASD game controls don't pop up Chinese IME candidate boxes (V5 Spec 4.3).
pub fn switch_foreground_ime_english() {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return;
        }
        let ime_wnd = ImmGetDefaultIMEWnd(fg);
        if !ime_wnd.0.is_null() {
            // Conversion mode 0 = Alphanumeric (English)
            let _ = PostMessageW(
                ime_wnd,
                WM_IME_CONTROL,
                WPARAM(IMC_SETCONVERSIONMODE as usize),
                LPARAM(0),
            );
        }
    }
}

pub fn lock_workstation() -> Result<()> {
    unsafe {
        LockWorkStation()?;
        Ok(())
    }
}

pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return None;
        }
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 1_000_000 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn set_clipboard_text(text: &str) -> Result<()> {
    unsafe {
        OpenClipboard(HWND::default()).map_err(|e| anyhow!("OpenClipboard failed: {e}"))?;
        let res = (|| -> Result<()> {
            EmptyClipboard()?;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            wide.push(0);
            let bytes = wide.len() * 2;
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
            let ptr = GlobalLock(hglobal) as *mut u16;
            if ptr.is_null() {
                return Err(anyhow!("GlobalLock returned null"));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hglobal);
            SetClipboardData(CF_UNICODETEXT, HANDLE(hglobal.0))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Converts a Windows `CF_DIB` payload into compressed PNG bytes (strictly bounded by `max_bytes`).
pub fn dib_bytes_to_png(dib: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    if bi_size < 40 {
        return None;
    }
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let comp = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
    let masks = if comp == 3 && bi_size == 40 { 12u32 } else { 0u32 };
    let palette_entries = if clr_used > 0 {
        clr_used
    } else if bpp <= 8 {
        1u32 << bpp
    } else {
        0
    };
    let pixel_offset = 14u32
        .saturating_add(bi_size)
        .saturating_add(masks)
        .saturating_add(palette_entries.saturating_mul(4));
    let total_size = 14usize.saturating_add(dib.len());
    let mut bmp = Vec::with_capacity(total_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(total_size as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);

    let img = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    let png = out.into_inner();
    if png.is_empty() || png.len() > max_bytes {
        return None;
    }
    Some(png)
}

/// Converts PNG bytes into a Windows `CF_DIB` payload (32-bit BGRA bottom-up BITMAPINFOHEADER).
pub fn png_bytes_to_dib(png_bytes: &[u8]) -> Result<Vec<u8>> {
    if png_bytes.is_empty() || png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(anyhow!("image clipboard payload exceeds 4 MB cap"));
    }
    let rgba = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| anyhow!("invalid PNG clipboard image: {e}"))?
        .to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err(anyhow!("unsupported clipboard image dimensions {w}x{h}"));
    }
    let pixel_bytes = (w as usize) * (h as usize) * 4;
    let mut dib = Vec::with_capacity(40 + pixel_bytes);
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(h as i32).to_le_bytes()); // positive height = bottom-up DIB
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]); // XPels, YPels, ClrUsed, ClrImportant
    for y in (0..h).rev() {
        for x in 0..w {
            let p = rgba.get_pixel(x, y);
            dib.push(p[2]); // B
            dib.push(p[1]); // G
            dib.push(p[0]); // R
            dib.push(p[3]); // A
        }
    }
    Ok(dib)
}

pub fn get_clipboard_image_png(max_bytes: usize) -> Option<Vec<u8>> {
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return None;
        }
        let result = (|| -> Option<Vec<u8>> {
            let handle = GetClipboardData(CF_DIB).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let sz = windows::Win32::System::Memory::GlobalSize(hglobal);
            if sz < 40 || sz > 64 * 1024 * 1024 {
                return None;
            }
            let ptr = GlobalLock(hglobal) as *const u8;
            if ptr.is_null() {
                return None;
            }
            let slice = std::slice::from_raw_parts(ptr, sz);
            let png = dib_bytes_to_png(slice, max_bytes);
            let _ = GlobalUnlock(hglobal);
            png
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn set_clipboard_image_png(png_bytes: &[u8]) -> Result<()> {
    let dib = png_bytes_to_dib(png_bytes)?;
    unsafe {
        OpenClipboard(HWND::default()).map_err(|e| anyhow!("OpenClipboard failed: {e}"))?;
        let res = (|| -> Result<()> {
            EmptyClipboard()?;
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, dib.len())?;
            let ptr = GlobalLock(hglobal) as *mut u8;
            if ptr.is_null() {
                return Err(anyhow!("GlobalLock returned null"));
            }
            std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr, dib.len());
            let _ = GlobalUnlock(hglobal);
            SetClipboardData(CF_DIB, HANDLE(hglobal.0))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn png_dib_roundtrip_respects_size_limit() {
        let img = image::RgbaImage::from_pixel(16, 12, image::Rgba([24, 144, 255, 255]));
        let mut cur = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cur, image::ImageFormat::Png)
            .unwrap();
        let png = cur.into_inner();
        let dib = png_bytes_to_dib(&png).unwrap();
        let back = dib_bytes_to_png(&dib, MAX_CLIPBOARD_IMAGE_BYTES).unwrap();
        let decoded = image::load_from_memory(&back).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (16, 12));
        assert_eq!(decoded.get_pixel(0, 0).0, [24, 144, 255, 255]);
        assert!(png_bytes_to_dib(&vec![0u8; MAX_CLIPBOARD_IMAGE_BYTES + 1]).is_err());
    }
}
