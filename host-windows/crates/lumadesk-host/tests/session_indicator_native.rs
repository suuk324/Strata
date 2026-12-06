#[path = "../src/session_indicator.rs"]
mod session_indicator;

use session_indicator::{create, set_connected};
use tao::event_loop::EventLoopBuilder;
use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};
use tao::window::WindowBuilder;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, SetThreadDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW,
    DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, HDESK,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, GetDesktopWindow, GetWindowLongW, IsWindowVisible, SetWindowLongW,
    SetWindowPos, ShowWindow, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT,
    GWL_EXSTYLE, HWND_TOP, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_SHOW, SW_SHOWNOACTIVATE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

#[test]
#[ignore = "requires an interactive Windows window station"]
fn indicator_passes_hit_tests_without_taking_focus() {
    let name: Vec<u16> = format!("StrataIndicatorTest_{}\0", std::process::id())
        .encode_utf16()
        .collect();
    let rights = DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0;
    let desktop = unsafe {
        CreateDesktopW(
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            rights,
            None,
        )
    }
    .expect("create isolated test desktop");

    // The worker owns only windows on the isolated desktop. It never switches
    // the user's input desktop. Closing the desktop follows worker shutdown.
    let desktop_handle = desktop.0 as usize;
    let result = std::thread::spawn(move || {
        unsafe { SetThreadDesktop(HDESK(desktop_handle as *mut _)) }
            .expect("bind worker to test desktop before creating windows");
        exercise_windows();
    })
    .join();
    unsafe { CloseDesktop(desktop) }.expect("close isolated test desktop");
    result.expect("test windows did not satisfy the native checks");
}

fn exercise_windows() {
    let event_loop = EventLoopBuilder::<()>::with_user_event()
        .with_any_thread(true)
        .build();
    let target = WindowBuilder::new()
        .with_title("Strata indicator regression target")
        .with_decorations(false)
        .with_visible(false)
        .build(&event_loop)
        .expect("build window behind the indicator");
    let indicator = create(&event_loop, &target).expect("build the production indicator");
    let below = HWND(target.hwnd() as *mut _);
    let overlay = HWND(indicator.hwnd() as *mut _);
    let parent = unsafe { GetDesktopWindow() };
    let placement = SWP_NOACTIVATE | SWP_FRAMECHANGED;
    unsafe {
        SetWindowPos(below, HWND_TOP, 100, 100, 260, 110, placement)
            .expect("position the target window");
        SetWindowPos(overlay, HWND_TOPMOST, 120, 130, 166, 34, placement)
            .expect("position the window over the target");
        let _ = ShowWindow(below, SW_SHOW);
        let _ = SetActiveWindow(below);
    }
    assert_eq!(unsafe { GetActiveWindow() }, below);
    assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());

    let hit = |point| unsafe {
        ChildWindowFromPointEx(
            parent,
            point,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
        )
    };
    for _ in 0..2 {
        set_connected(&indicator, true);
        assert!(unsafe { IsWindowVisible(overlay) }.as_bool());
        assert_eq!(unsafe { GetActiveWindow() }, below);
        for row in 0..4 {
            for column in 0..5 {
                let point = POINT {
                    x: 130 + column * 34,
                    y: 135 + row * 7,
                };
                assert_eq!(hit(point), below, "hit at ({}, {})", point.x, point.y);
            }
        }
        set_connected(&indicator, false);
        assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());
    }
    println!("2 display cycles; 40/40 native hit tests on the underlying window");

    // An opaque control must intercept the same point, proving the test
    // would detect a blocking overlay rather than merely missing it.
    let style = unsafe { GetWindowLongW(overlay, GWL_EXSTYLE) };
    let blocking = style & !((WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as i32);
    unsafe {
        SetWindowLongW(overlay, GWL_EXSTYLE, blocking);
        let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
        SetWindowPos(
            overlay,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            placement | SWP_NOMOVE | SWP_NOSIZE,
        )
        .expect("raise the blocking control without taking focus");
    }
    assert_eq!(hit(POINT { x: 145, y: 146 }), overlay);
    set_connected(&indicator, true);
    assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());
    assert_eq!(hit(POINT { x: 145, y: 146 }), below);
    println!("opaque control intercepted the point; production guard hid it");
}
