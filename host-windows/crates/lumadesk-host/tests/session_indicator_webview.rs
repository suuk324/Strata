#[path = "../src/session_indicator.rs"]
mod session_indicator;

use session_indicator::{create, set_connected};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;
use tao::event_loop::EventLoopBuilder;
use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};
use tao::window::WindowBuilder;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, IsWindowVisible, GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use wry::{WebContext, WebViewBuilder};

#[test]
#[ignore = "requires a Windows session with WebView2 Runtime"]
fn attaching_webview_keeps_the_hidden_indicator_click_through() {
    // WebView2 needs the user's window station. Both top-level test windows
    // remain hidden and use a dedicated browser profile.
    let (completed, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let event_loop = EventLoopBuilder::<()>::with_user_event()
            .with_any_thread(true)
            .build();
        let target = WindowBuilder::new()
            .with_visible(false)
            .build(&event_loop)
            .expect("build hidden reference window");
        let indicator = create(&event_loop, &target).expect("build the production indicator");
        let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/session-indicator-tests")
            .join(format!("webview-profile-{}", std::process::id()));
        let mut context = WebContext::new(Some(profile));
        let webview = WebViewBuilder::with_web_context(&mut context)
            .with_html(include_str!("../src/pill.html"))
            .with_transparent(true)
            .build(&indicator)
            .expect("attach the production indicator HTML");
        let hwnd = HWND(indicator.hwnd() as *mut core::ffi::c_void);
        let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(style & WS_EX_LAYERED.0, 0);
        assert_ne!(style & WS_EX_TRANSPARENT.0, 0);
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        set_connected(&indicator, false);
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        drop(webview);
        completed.send(()).expect("notify test runner");
    });
    result
        .recv_timeout(Duration::from_secs(20))
        .expect("WebView2 test must complete without showing any window");
    worker.join().expect("finish WebView2 worker");
}
