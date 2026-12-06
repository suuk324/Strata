use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event_loop::EventLoopWindowTarget;
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Window, WindowBuilder};
use tracing::warn;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, ShowWindow, GWL_EXSTYLE, SW_HIDE, SW_SHOWNOACTIVATE, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
};

pub(super) fn create<T: 'static>(
    event_loop: &EventLoopWindowTarget<T>,
    main_window: &Window,
) -> Option<Window> {
    let width = 166.0;
    let height = 34.0;
    let position = main_window
        .current_monitor()
        .map(|monitor| {
            let scale = monitor.scale_factor();
            let origin = monitor.position().to_logical::<f64>(scale);
            let size = monitor.size().to_logical::<f64>(scale);
            LogicalPosition::new(origin.x + size.width - width - 18.0, origin.y + 18.0)
        })
        .unwrap_or_else(|| LogicalPosition::new(400.0, 640.0));

    let window = WindowBuilder::new()
        .with_title("Strata 叠境 · 正在被控")
        .with_focused(false)
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(width, height))
        .with_position(position)
        .build(event_loop)
        .ok()?;

    if let Err(error) = window.set_ignore_cursor_events(true) {
        warn!("Could not make session indicator click-through: {error}");
        return None;
    }
    Some(window)
}

pub(super) fn set_connected(indicator: &Window, connected: bool) {
    let hwnd = HWND(indicator.hwnd() as *mut core::ffi::c_void);
    let required = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let click_through = style & required == required;
    if connected && !click_through {
        warn!("Keeping session indicator hidden without click-through style");
    }
    let command = if connected && click_through {
        SW_SHOWNOACTIVATE
    } else {
        SW_HIDE
    };
    let _ = unsafe { ShowWindow(hwnd, command) };
}
