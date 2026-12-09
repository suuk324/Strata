//! Windows input injection (Mouse abs/rel, buttons, smooth wheel, scancode keyboard,
//! non-clipboard KEYEVENTF_UNICODE UTF-16 text injection, CapsLock/NumLock sync,
//! Game Mode auto-EN IME switch, clipboard, and lock screen).
//! Tracks held keys & buttons so disconnecting never leaves a key stuck down.

use std::time::{Duration, Instant};

pub mod gamepad;

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use lumadesk_proto::media::InputEvent;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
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
    InitializeTouchInjection, InjectSyntheticPointerInput, InjectTouchInput, POINTER_FLAG_CANCELED,
    POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, PostMessageW, PT_PEN, PT_TOUCH, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_IME_CONTROL,
};

const TOUCH_FEEDBACK_DEFAULT: u32 = 0x1;
const TOUCH_FLAG_NONE: u32 = 0x0;
const TOUCH_MASK_CONTACTAREA: u32 = 0x1;
const TOUCH_MASK_ORIENTATION: u32 = 0x2;
const TOUCH_MASK_PRESSURE: u32 = 0x4;

const PEN_FLAG_BARREL: u32 = 0x1;
const PEN_FLAG_ERASER: u32 = 0x4;
const PEN_MASK_PRESSURE: u32 = 0x1;
const PEN_MASK_TILT_X: u32 = 0x4;
const PEN_MASK_TILT_Y: u32 = 0x8;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Win32 `HSYNTHETICPOINTERDEVICE` is a process-wide kernel object handle safe to move across worker threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SendSyntheticHandle(HSYNTHETICPOINTERDEVICE);
unsafe impl Send for SendSyntheticHandle {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TouchBackend {
    Uninitialized,
    Synthetic(SendSyntheticHandle),
    Legacy,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PenBackend {
    Uninitialized,
    Synthetic(SendSyntheticHandle),
    Failed,
}

/// Maps normalized `[0, 65535]` coordinates onto the target monitor's virtual-screen pixel rect
/// (fully preserving negative left/top coordinates on multi-monitor layouts).
pub fn map_norm_to_display_pixel(rect: RECT, x_norm: u16, y_norm: u16) -> (i32, i32) {
    let mon_w = (rect.right - rect.left - 1).max(1) as f64;
    let mon_h = (rect.bottom - rect.top - 1).max(1) as f64;
    let px = (rect.left as f64 + (x_norm as f64 / 65535.0) * mon_w).round() as i32;
    let py = (rect.top as f64 + (y_norm as f64 / 65535.0) * mon_h).round() as i32;
    let max_x = (rect.right - 1).max(rect.left);
    let max_y = (rect.bottom - 1).max(rect.top);
    (px.clamp(rect.left, max_x), py.clamp(rect.top, max_y))
}

/// Clamps a touch contact area strictly within `display_rect` without truncating negative monitor coordinates.
pub fn compute_contact_rect(rect: RECT, px: i32, py: i32, radius: i32) -> RECT {
    let min_x = rect.left;
    let min_y = rect.top;
    let max_x = (rect.right - 1).max(min_x);
    let max_y = (rect.bottom - 1).max(min_y);
    RECT {
        left: (px - radius).clamp(min_x, max_x),
        top: (py - radius).clamp(min_y, max_y),
        right: (px + radius).clamp(min_x, max_x),
        bottom: (py + radius).clamp(min_y, max_y),
    }
}

/// Splits contiguous touch updates into atomic multi-touch frames so simultaneous fingers submit in
/// ONE Win32 pointer injection call, while splitting if the same finger ID transitions twice (e.g. fast Down+Up).
fn split_atomic_touch_frames(contacts: &[(u32, u8, u16, u16)]) -> Vec<Vec<(u32, u8, u16, u16)>> {
    let mut frames: Vec<Vec<(u32, u8, u16, u16)>> = Vec::new();
    let mut cur: Vec<(u32, u8, u16, u16)> = Vec::new();
    let mut seen_ids: HashSet<u32> = HashSet::new();
    for &item in contacts {
        if seen_ids.contains(&item.0) && !cur.is_empty() {
            frames.push(std::mem::take(&mut cur));
            seen_ids.clear();
        }
        seen_ids.insert(item.0);
        cur.push(item);
    }
    if !cur.is_empty() {
        frames.push(cur);
    }
    frames
}

pub struct InputInjector {
    display_rect: RECT,
    held_keys: HashSet<(u16, u16, bool)>,
    held_buttons: HashSet<u8>,
    touch_backend: TouchBackend,
    #[cfg(test)]
    touch_frames: Option<std::cell::RefCell<Vec<Vec<POINTER_TOUCH_INFO>>>>,
    pen_backend: PenBackend,
    active_touches: HashMap<u32, (i32, i32, Instant)>,
    pen_active: bool,
    last_pen_pos: (i32, i32),
    uipi_blocked_flag: bool,
}

impl InputInjector {
    pub fn new(display_rect: RECT) -> Self {
        Self {
            display_rect,
            held_keys: HashSet::new(),
            held_buttons: HashSet::new(),
            touch_backend: TouchBackend::Uninitialized,
            #[cfg(test)]
            touch_frames: None,
            pen_backend: PenBackend::Uninitialized,
            active_touches: HashMap::new(),
            pen_active: false,
            last_pen_pos: (display_rect.left, display_rect.top),
            uipi_blocked_flag: false,
        }
    }

    pub fn set_display_rect(&mut self, rect: RECT) {
        self.display_rect = rect;
    }

    /// Returns true once if synthetic touch/pen injection recently hit a UIPI/UAC privilege error.
    pub fn take_uipi_blocked(&mut self) -> bool {
        std::mem::replace(&mut self.uipi_blocked_flag, false)
    }

    /// Applies an event batch, coalescing contiguous multi-touch contacts into atomic pointer frames.
    pub fn apply_events(&mut self, events: &[InputEvent]) {
        let mut idx = 0usize;
        while idx < events.len() {
            if matches!(events[idx], InputEvent::TouchContact { .. }) {
                let mut batch = Vec::new();
                while idx < events.len() {
                    if let InputEvent::TouchContact {
                        id,
                        phase,
                        x_norm,
                        y_norm,
                    } = events[idx]
                    {
                        batch.push((id, phase, x_norm, y_norm));
                        idx += 1;
                    } else {
                        break;
                    }
                }
                for frame_updates in split_atomic_touch_frames(&batch) {
                    self.inject_touch_frame(&frame_updates);
                }
            } else {
                self.apply_event(&events[idx]);
                idx += 1;
            }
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
                // Handled by optional ViGEmBus bridge in server.rs
            }
            InputEvent::TouchContact {
                id,
                phase,
                x_norm,
                y_norm,
            } => {
                self.inject_touch_frame(&[(*id, *phase, *x_norm, *y_norm)]);
            }
            InputEvent::PenContact {
                phase,
                x_norm,
                y_norm,
                pressure,
                tilt_x,
                tilt_y,
                buttons,
            } => {
                self.inject_pen_contact(*phase, *x_norm, *y_norm, *pressure, *tilt_x, *tilt_y, *buttons);
            }
        }
    }

    /// Safely releases all held keys, mouse buttons, multi-touch contacts & pen state.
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
            let drained: Vec<_> = self.active_touches.drain().collect();
            let touches: Vec<POINTER_TOUCH_INFO> = drained
                .into_iter()
                .map(|(id, (px, py, _))| {
                    self.make_touch_info(id, px, py, POINTER_FLAG_UP | POINTER_FLAG_CANCELED)
                })
                .collect();
            let _ = self.submit_touch_slice(&touches);
        }
        if self.pen_active {
            self.pen_active = false;
            let (px, py) = self.last_pen_pos;
            let pen = self.make_pen_info(px, py, 0, 0, 0, 0, POINTER_FLAG_UP | POINTER_FLAG_CANCELED);
            let _ = self.submit_pen_info(pen);
        }
    }

    fn ensure_touch_backend(&mut self) -> bool {
        #[cfg(test)]
        if self.touch_frames.is_some() {
            return true;
        }
        match self.touch_backend {
            TouchBackend::Synthetic(_) | TouchBackend::Legacy => return true,
            TouchBackend::Failed => return false,
            TouchBackend::Uninitialized => {}
        }
        unsafe {
            // Prefer Windows 10 1809+ Synthetic Pointer Device for multi-monitor & DPI accuracy.
            match CreateSyntheticPointerDevice(PT_TOUCH, 10, POINTER_FEEDBACK_DEFAULT) {
                Ok(handle) => {
                    tracing::info!("Touch backend initialized: CreateSyntheticPointerDevice(PT_TOUCH, 10)");
                    self.touch_backend = TouchBackend::Synthetic(SendSyntheticHandle(handle));
                    return true;
                }
                Err(err) => {
                    tracing::warn!(
                        "CreateSyntheticPointerDevice(PT_TOUCH) unavailable ({err}), falling back to InitializeTouchInjection"
                    );
                }
            }
            if InitializeTouchInjection(
                10,
                windows::Win32::UI::Input::Pointer::TOUCH_FEEDBACK_MODE(TOUCH_FEEDBACK_DEFAULT),
            )
            .is_ok()
            {
                tracing::info!("Touch backend initialized: InitializeTouchInjection(10)");
                self.touch_backend = TouchBackend::Legacy;
                true
            } else {
                tracing::warn!("Touch injection initialization failed on both Synthetic & Legacy backends");
                self.touch_backend = TouchBackend::Failed;
                false
            }
        }
    }

    fn ensure_pen_backend(&mut self) -> bool {
        match self.pen_backend {
            PenBackend::Synthetic(_) => return true,
            PenBackend::Failed => return false,
            PenBackend::Uninitialized => {}
        }
        unsafe {
            match CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) {
                Ok(handle) => {
                    tracing::info!("Stylus backend initialized: CreateSyntheticPointerDevice(PT_PEN)");
                    self.pen_backend = PenBackend::Synthetic(SendSyntheticHandle(handle));
                    true
                }
                Err(err) => {
                    tracing::warn!("CreateSyntheticPointerDevice(PT_PEN) unavailable: {err}");
                    self.pen_backend = PenBackend::Failed;
                    false
                }
            }
        }
    }

    fn submit_touch_slice(&self, touches: &[POINTER_TOUCH_INFO]) -> windows::core::Result<()> {
        #[cfg(test)]
        if let Some(frames) = &self.touch_frames {
            frames.borrow_mut().push(touches.to_vec());
            return Ok(());
        }
        if touches.is_empty() {
            return Ok(());
        }
        unsafe {
            match self.touch_backend {
                TouchBackend::Synthetic(SendSyntheticHandle(handle)) => {
                    let wrapped: Vec<POINTER_TYPE_INFO> = touches
                        .iter()
                        .copied()
                        .map(|touch_info| POINTER_TYPE_INFO {
                            r#type: PT_TOUCH,
                            Anonymous: POINTER_TYPE_INFO_0 {
                                touchInfo: touch_info,
                            },
                        })
                        .collect();
                    InjectSyntheticPointerInput(handle, &wrapped)
                }
                TouchBackend::Legacy => InjectTouchInput(touches),
                _ => Ok(()),
            }
        }
    }

    fn submit_pen_info(&self, pen_info: POINTER_PEN_INFO) -> windows::core::Result<()> {
        unsafe {
            if let PenBackend::Synthetic(SendSyntheticHandle(handle)) = self.pen_backend {
                let wrapped = [POINTER_TYPE_INFO {
                    r#type: PT_PEN,
                    Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info },
                }];
                InjectSyntheticPointerInput(handle, &wrapped)
            } else {
                Ok(())
            }
        }
    }

    fn make_touch_info(
        &self,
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
        info.rcContact = compute_contact_rect(self.display_rect, px, py, 2);
        info.orientation = 90;
        // Win32 POINTER_TOUCH_INFO.pressure MUST be in [0, 1024]
        info.pressure = 512;
        info
    }

    #[allow(clippy::too_many_arguments)]
    fn make_pen_info(
        &self,
        px: i32,
        py: i32,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
        flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
    ) -> POINTER_PEN_INFO {
        let mut pen_flags = 0u32;
        if (buttons & 0x01) != 0 {
            pen_flags |= PEN_FLAG_BARREL;
        }
        if (buttons & 0x02) != 0 {
            pen_flags |= PEN_FLAG_ERASER;
        }
        let mut info = POINTER_PEN_INFO::default();
        info.pointerInfo = POINTER_INFO {
            pointerType: PT_PEN,
            pointerId: 1,
            pointerFlags: flags,
            ptPixelLocation: POINT { x: px, y: py },
            ..Default::default()
        };
        info.penFlags = pen_flags;
        info.penMask = PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
        info.pressure = (pressure as u32).min(1024);
        info.tiltX = (tilt_x as i32).clamp(-90, 90);
        info.tiltY = (tilt_y as i32).clamp(-90, 90);
        info
    }

    fn inject_touch_frame(&mut self, updates: &[(u32, u8, u16, u16)]) {
        if updates.is_empty() || !self.ensure_touch_backend() {
            return;
        }
        let now = Instant::now();
        let repeated_downs: HashSet<_> = updates.iter()
            .filter_map(|&(id, phase, _, _)| (phase == 0).then_some(id))
            .collect();
        let mut released = Vec::new();
        let mut release_frame = Vec::new();
        for (&id, &(x, y, last_seen)) in &self.active_touches {
            let flags = if repeated_downs.contains(&id) {
                released.push(id);
                POINTER_FLAG_UP
            } else if now.duration_since(last_seen) >= Duration::from_millis(500) {
                released.push(id);
                POINTER_FLAG_UP | POINTER_FLAG_CANCELED
            } else {
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
            };
            release_frame.push(self.make_touch_info(id, x, y, flags));
        }
        if !released.is_empty() {
            if let Err(err) = self.submit_touch_slice(&release_frame) {
                tracing::warn!("Failed to release stale or reused touch contacts: {err}");
                return;
            }
            for id in released {
                self.active_touches.remove(&id);
            }
        }

        let mut next_active = self.active_touches.clone();
        let mut updated_ids: HashSet<u32> = HashSet::with_capacity(updates.len());
        let mut frame: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(self.active_touches.len() + updates.len());

        for &(id, phase, x_norm, y_norm) in updates {
            let (px, py) = map_norm_to_display_pixel(self.display_rect, x_norm, y_norm);
            let existed = self.active_touches.contains_key(&id);
            match phase {
                0 => {
                    if !existed && next_active.len() >= 10 {
                        continue;
                    }
                    let flags = if existed {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    };
                    next_active.insert(id, (px, py, now));
                    updated_ids.insert(id);
                    frame.push(self.make_touch_info(id, px, py, flags));
                }
                1 => {
                    if !existed && next_active.len() >= 10 {
                        continue;
                    }
                    let flags = if existed {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    };
                    next_active.insert(id, (px, py, now));
                    updated_ids.insert(id);
                    frame.push(self.make_touch_info(id, px, py, flags));
                }
                2 | 3 => {
                    if !existed {
                        continue;
                    }
                    next_active.remove(&id);
                    updated_ids.insert(id);
                    let flags = if phase == 3 {
                        POINTER_FLAG_UP | POINTER_FLAG_CANCELED
                    } else {
                        POINTER_FLAG_UP
                    };
                    frame.push(self.make_touch_info(id, px, py, flags));
                }
                _ => continue,
            }
        }

        if frame.is_empty() {
            return;
        }

        // Include all other still-active fingers as UPDATE in the same atomic Win32 frame.
        for (&other_id, &(ox, oy, _)) in &self.active_touches {
            if !updated_ids.contains(&other_id) {
                frame.push(self.make_touch_info(
                    other_id,
                    ox,
                    oy,
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                ));
            }
        }

        match self.submit_touch_slice(&frame) {
            Ok(()) => {
                self.active_touches = next_active;
            }
            Err(err) => {
                tracing::warn!(
                    "Multi-touch pointer injection failed ({} contacts): {err}; resetting active touches to prevent deadlock",
                    frame.len()
                );
                // E_ACCESSDENIED (0x80070005) typically means foreground window is elevated (UIPI).
                if err.code().0 as u32 == 0x8007_0005 {
                    self.uipi_blocked_flag = true;
                }
                let drained: Vec<_> = self.active_touches.drain().collect();
                if !drained.is_empty() {
                    let cancel_frame: Vec<POINTER_TOUCH_INFO> = drained
                        .into_iter()
                        .map(|(cid, (cx, cy, _))| {
                            self.make_touch_info(cid, cx, cy, POINTER_FLAG_UP | POINTER_FLAG_CANCELED)
                        })
                        .collect();
                    let _ = self.submit_touch_slice(&cancel_frame);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inject_pen_contact(
        &mut self,
        phase: u8,
        x_norm: u16,
        y_norm: u16,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
    ) {
        if !self.ensure_pen_backend() {
            return;
        }
        let (px, py) = map_norm_to_display_pixel(self.display_rect, x_norm, y_norm);
        let (flags, next_active) = match phase {
            0 => {
                let f = if self.pen_active {
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                } else {
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                };
                (f, true)
            }
            1 => {
                let f = if self.pen_active {
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                } else {
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                };
                (f, true)
            }
            2 => {
                if !self.pen_active {
                    return;
                }
                (POINTER_FLAG_UP | POINTER_FLAG_INRANGE, false)
            }
            3 => {
                if !self.pen_active {
                    return;
                }
                (POINTER_FLAG_UP | POINTER_FLAG_CANCELED, false)
            }
            4 => (POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE, false),
            _ => return,
        };
        let pen = self.make_pen_info(px, py, pressure, tilt_x, tilt_y, buttons, flags);
        match self.submit_pen_info(pen) {
            Ok(()) => {
                self.pen_active = next_active;
                self.last_pen_pos = (px, py);
            }
            Err(err) => {
                tracing::warn!("Stylus injection failed: {err}");
                if err.code().0 as u32 == 0x8007_0005 {
                    self.uipi_blocked_flag = true;
                }
                self.pen_active = false;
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
        unsafe {
            if let TouchBackend::Synthetic(SendSyntheticHandle(handle)) = self.touch_backend {
                DestroySyntheticPointerDevice(handle);
            }
            if let PenBackend::Synthetic(SendSyntheticHandle(handle)) = self.pen_backend {
                DestroySyntheticPointerDevice(handle);
            }
        }
    }
}

/// Returns the monotonically incrementing Windows clipboard sequence number (changes on every copy).
pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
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

    #[test]
    fn negative_secondary_monitor_touch_coords_and_contact_rect_stay_valid() {
        // Secondary monitor positioned to the left and slightly above primary
        let left_monitor = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        let (px0, py0) = map_norm_to_display_pixel(left_monitor, 0, 0);
        assert_eq!((px0, py0), (-1920, -200));
        let rc0 = compute_contact_rect(left_monitor, px0, py0, 2);
        assert_eq!(rc0.left, -1920);
        assert_eq!(rc0.top, -200);
        assert_eq!(rc0.right, -1918);
        assert_eq!(rc0.bottom, -198);

        let (px_mid, py_mid) = map_norm_to_display_pixel(left_monitor, 32768, 32768);
        assert!(px_mid < 0 && px_mid > -1920);
        let rc_mid = compute_contact_rect(left_monitor, px_mid, py_mid, 2);
        assert_eq!(rc_mid.right - rc_mid.left, 4);
        assert_eq!(rc_mid.bottom - rc_mid.top, 4);

        let (px_end, py_end) = map_norm_to_display_pixel(left_monitor, 65535, 65535);
        assert_eq!((px_end, py_end), (-1, 879));
        let rc_end = compute_contact_rect(left_monitor, px_end, py_end, 2);
        assert_eq!(rc_end.right, -1);
        assert_eq!(rc_end.bottom, 879);
    }

    #[test]
    fn atomic_touch_frame_splitter_batches_parallel_fingers_and_preserves_rapid_tap() {
        // 3 simultaneous fingers move in one frame, then finger 1 lifts in the same UDP batch
        let raw = vec![
            (1, 0, 1000, 1000),
            (2, 0, 2000, 2000),
            (3, 1, 3000, 3000),
            (1, 2, 1000, 1000),
        ];
        let frames = split_atomic_touch_frames(&raw);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), 3);
        assert_eq!(frames[1], vec![(1, 2, 1000, 1000)]);
    }

    #[test]
    fn pen_info_clamps_pressure_and_tilt_bounds() {
        let injector = InputInjector::new(RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        });
        let pen = injector.make_pen_info(100, 200, 5000, -120, 110, 0x03, POINTER_FLAG_DOWN);
        assert_eq!(pen.pressure, 1024);
        assert_eq!(pen.tiltX, -90);
        assert_eq!(pen.tiltY, 90);
        assert_eq!(pen.penFlags, PEN_FLAG_BARREL | PEN_FLAG_ERASER);
    }
}

#[cfg(test)]
mod touch_recovery_tests {
    use super::*;

    fn contact(id: u32, phase: u8) -> InputEvent {
        InputEvent::TouchContact { id, phase, x_norm: 1000, y_norm: 2000 }
    }

    #[test]
    fn stale_contact_is_cancelled_before_new_contact_moves() {
        let mut injector = InputInjector::new(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        injector.touch_frames = Some(Default::default());
        injector.apply_events(&[contact(1, 0)]);
        injector.active_touches.get_mut(&1).unwrap().2 -= Duration::from_millis(600);
        injector.apply_events(&[contact(2, 0), contact(2, 1)]);
        let frames = injector.touch_frames.as_ref().unwrap().borrow();
        assert_eq!(frames[1][0].pointerInfo.pointerId, 1);
        assert_eq!(frames[1][0].pointerInfo.pointerFlags, POINTER_FLAG_UP | POINTER_FLAG_CANCELED);
        assert!(frames[2..].iter().all(|frame| frame.len() == 1 && frame[0].pointerInfo.pointerId == 2));
    }

    #[test]
    fn simultaneous_contacts_are_submitted_in_one_frame() {
        let mut injector = InputInjector::new(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        injector.touch_frames = Some(Default::default());
        injector.apply_events(&[contact(1, 0), contact(2, 0)]);
        let frames = injector.touch_frames.as_ref().unwrap().borrow();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), 2);
        assert!(frames[0].iter().all(|touch| (touch.pointerInfo.pointerFlags & POINTER_FLAG_DOWN).0 != 0));
    }
}
