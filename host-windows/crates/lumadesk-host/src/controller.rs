use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context, Result};
use lumadesk_net::dpapi::{protect_bytes_b64, unprotect_bytes_b64};
use lumadesk_proto::client::recovery::RecoverableStream;
use lumadesk_proto::client::session::{
    CloseOutcome, ConnectionIdentity, Credential, StreamEvent,
};
use lumadesk_proto::client::video::EncodedFrame;
use lumadesk_proto::client::wan::{connect_with_fallback, resolve_address};
use lumadesk_proto::control::DisplayInfo;
use lumadesk_proto::crypto::random_bytes;
use lumadesk_proto::media::InputEvent;
use serde::{Deserialize, Serialize};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::EventLoopBuilderExtWindows;
use tao::window::{Fullscreen, Icon, WindowBuilder};
use wry::http::{Request, Response};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

const ORIGIN: &str = "https://strata-controller.localhost/";
const HTML: &str = include_str!("controller.html");
const TITLE: &str = "Strata 叠境 · 控制电脑";

#[derive(Clone, Serialize)]
struct Status {
    phase: &'static str,
    message: String,
    host: String,
    input: bool,
    rtt_ms: Option<u64>,
    generation: u64,
    audio: bool,
    displays: Vec<DisplayInfo>,
    clipboard_available: bool,
}

struct ViewState {
    status: Status,
    frames: VecDeque<EncodedFrame>,
    audio_frames: VecDeque<Vec<u8>>,
    clipboard: Option<String>,
    waiting_for_keyframe: bool,
    recover_decoder: bool,
}

type Shared = Arc<Mutex<ViewState>>;

#[derive(Clone, Deserialize, Serialize)]
struct SavedHost {
    name: String,
    address: String,
    fingerprint: String,
    identity: [u8; 32],
    token: String,
    #[serde(default)]
    device_code: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DeviceBook {
    client_id: String,
    hosts: Vec<SavedHost>,
}

struct Target {
    address: String,
    fingerprint: String,
    pinned_identity: Option<[u8; 32]>,
    pin: Option<String>,
    token: Option<String>,
    relay_device_code: Option<String>,
    known_device_code: Option<String>,
    high_quality: bool,
}

enum WorkerAction {
    Input(Vec<InputEvent>),
    SelectDisplay(u32),
    SendClipboard(String),
}

struct Worker {
    thread: JoinHandle<()>,
    stop: Arc<AtomicBool>,
    input: mpsc::SyncSender<(u64, WorkerAction)>,
    pointer: Arc<Mutex<Option<(u64, u16, u16)>>>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Connect {
        address: String,
        fingerprint: String,
        pin: String,
        high_quality: bool,
    },
    Reconnect {
        fingerprint: String,
        high_quality: bool,
        #[serde(default)]
        use_relay: bool,
    },
    Forget {
        fingerprint: String,
    },
    Disconnect,
    Fullscreen { enabled: bool },
    SelectDisplay { generation: u64, index: u32 },
    SendClipboard { generation: u64, text: String },
    Input {
        generation: u64,
        events: Vec<InputEvent>,
    },
    Pointer {
        generation: u64,
        x: u16,
        y: u16,
    },
    ResetDecoder { generation: u64 },
}

pub(super) fn saved_devices() -> Result<Vec<serde_json::Value>> {
    let book = load_book(&super::default_appdata_dir().join("controller.dat"))?;
    Ok(public_devices(&book))
}

fn public_devices(book: &DeviceBook) -> Vec<serde_json::Value> {
    book.hosts.iter().map(|host| {
        serde_json::json!({ "name": host.name, "address": host.address, "fingerprint": host.fingerprint })
    }).collect()
}

fn reconnect_command(fingerprint: String) -> Command {
    Command::Reconnect { fingerprint, high_quality: false, use_relay: false }
}

pub fn run() -> Result<()> {
    use windows::core::w;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, RegisterWindowMessageW, MSG};

    let target = std::env::args().find_map(|arg| {
        arg.strip_prefix("--connect-fingerprint=")
            .and_then(|value| u64::from_str_radix(value, 16).ok())
    });
    let open_device = unsafe { RegisterWindowMessageW(w!("Strata_Controller_ConnectDevice_v310")) };
    let Some(instance) = super::SingleInstanceGuard::acquire_named(
        w!("Local\\Strata_Controller_SingleInstance"),
        w!("Strata 叠境 · 控制电脑"),
    )?
    else {
        if let Some(target) = target.filter(|_| open_device != 0) {
            unsafe {
                if let Ok(hwnd) = FindWindowW(None, w!("Strata 叠境 · 控制电脑")) {
                    let _ = PostMessageW(hwnd, open_device, WPARAM(target as u32 as usize), LPARAM((target >> 32) as u32 as isize));
                }
            }
        }
        return Ok(());
    };
    lumadesk_capture::ensure_dpi_aware();
    let message_proxy = Arc::new(Mutex::new(None::<EventLoopProxy<Command>>));
    let hook = message_proxy.clone();
    let event_loop = EventLoopBuilder::<Command>::with_user_event()
        .with_msg_hook(move |raw| {
            let message = unsafe { &*(raw.cast::<MSG>()) };
            if open_device == 0 || message.message != open_device {
                return false;
            }
            let target = (message.lParam.0 as u32 as u64) << 32 | (message.wParam.0 as u32 as u64);
            if let Some(proxy) = hook.lock().unwrap().as_ref() {
                let _ = proxy.send_event(reconnect_command(format!("{target:016X}")));
            }
            true
        })
        .build();
    let proxy = event_loop.create_proxy();
    *message_proxy.lock().unwrap() = Some(proxy.clone());
    if let Some(target) = target {
        let _ = proxy.send_event(reconnect_command(format!("{target:016X}")));
    }
    let (rgba, width, height) = super::build_brand_rgba_icon();
    let window = WindowBuilder::new()
        .with_title(TITLE)
        .with_window_icon(Icon::from_rgba(rgba, width, height).ok())
        .with_inner_size(LogicalSize::new(1110.0, 720.0))
        .with_min_inner_size(LogicalSize::new(700.0, 470.0))
        .build(&event_loop)?;
    let data_dir = super::default_appdata_dir();
    let book_path = data_dir.join("controller.dat");
    let book_result = load_book(&book_path);
    let (book, initial_message) = match book_result {
        Ok(book) => (book, "选择已配对电脑或添加新电脑".to_owned()),
        Err(_) => return Err(anyhow!("无法读取此 Windows 用户保存的配对设备资料")),
    };
    let book = Arc::new(Mutex::new(book));
    let shared = Arc::new(Mutex::new(ViewState {
        status: Status {
            phase: "idle",
            message: initial_message,
            host: String::new(),
            input: false,
            rtt_ms: None,
            generation: 0,
            audio: false,
            displays: Vec::new(),
            clipboard_available: false,
        },
        frames: VecDeque::new(),
        audio_frames: VecDeque::new(),
        clipboard: None,
        waiting_for_keyframe: true,
        recover_decoder: false,
    }));
    let resource_state = shared.clone();
    let resource_book = book.clone();
    let mut context = WebContext::new(Some(super::webview_data_dir("controller")));
    let webview = WebViewBuilder::with_web_context(&mut context)
        .with_https_scheme(true)
        .with_browser_accelerator_keys(false)
        .with_clipboard(true)
        .with_navigation_handler(|url| url == ORIGIN || url == "strata-controller://localhost/")
        .with_custom_protocol("strata-controller".into(), move |_id, request| {
            respond(request, &resource_state, &resource_book)
        })
        .with_ipc_handler(move |request| {
            if request.body().len() <= 8192 {
                if let Ok(command) = serde_json::from_str::<Command>(request.body()) {
                    let _ = proxy.send_event(command);
                }
            }
        })
        .with_url("strata-controller://localhost/")
        .build(&window)
        .context("无法打开远控窗口，请检查 WebView2 Runtime")?;

    let mut worker: Option<Worker> = None;
    let mut quitting = false;
    event_loop.run(move |event, _, control_flow| {
        let _keep_window = (&window, &webview, &instance);
        *control_flow = ControlFlow::Wait;
        if worker
            .as_ref()
            .is_some_and(|item| item.thread.is_finished())
        {
            if let Some(finished) = worker.take() {
                let _ = finished.thread.join();
            }
        }
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                quitting = true;
                if let Some(item) = &worker {
                    item.stop.store(true, Ordering::Release);
                }
            }
            Event::UserEvent(Command::Fullscreen { enabled }) if !quitting => {
                window.set_fullscreen(enabled.then(|| Fullscreen::Borderless(window.current_monitor())));
                let _ = webview.evaluate_script(&format!("window.setRemoteFullscreen({enabled});"));
            }
            Event::UserEvent(command) if !quitting => {
                if let Err(error) = handle_command(command, &mut worker, &shared, &book, &book_path)
                {
                    set_status(&shared, "error", error.to_string());
                }
            }
            _ => {}
        }
        if quitting {
            *control_flow = if worker.is_some() {
                ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(30))
            } else {
                ControlFlow::Exit
            };
        }
    });
}

fn handle_command(
    command: Command,
    worker: &mut Option<Worker>,
    shared: &Shared,
    book: &Arc<Mutex<DeviceBook>>,
    book_path: &PathBuf,
) -> Result<()> {
    let target = match command {
        Command::Fullscreen { .. } => return Ok(()),
        Command::Connect {
            address,
            fingerprint,
            pin,
            high_quality,
        } if worker.is_none() => {
            let fingerprint = fingerprint.trim().to_ascii_uppercase();
            ensure!(
                fingerprint.len() == 16 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "请输入被控端显示的 16 位设备指纹"
            );
            ensure!(
                !pin.trim().is_empty() && pin.len() <= 64,
                "请输入被控电脑显示的验证码"
            );
            let address = address.trim().to_owned();
            ensure!(
                !address.is_empty() && address.len() <= 255,
                "请输入有效的电脑地址"
            );
            Target {
                address,
                fingerprint,
                pinned_identity: None,
                pin: Some(pin.trim().to_owned()),
                token: None,
                relay_device_code: None,
                known_device_code: None,
                high_quality,
            }
        }
        Command::Reconnect {
            fingerprint,
            high_quality,
            use_relay,
        } if worker.is_none() => {
            let saved = book
                .lock()
                .unwrap()
                .hosts
                .iter()
                .find(|host| host.fingerprint == fingerprint)
                .cloned()
                .ok_or_else(|| anyhow!("这台电脑没有配对记录"))?;
            Target {
                address: saved.address,
                fingerprint,
                pinned_identity: Some(saved.identity),
                pin: None,
                token: Some(saved.token),
                relay_device_code: if use_relay { saved.device_code.clone() } else { None },
                known_device_code: saved.device_code,
                high_quality,
            }
        }
        Command::Forget { fingerprint } if worker.is_none() => {
            let mut current = book.lock().unwrap();
            let mut updated = current.clone();
            updated.hosts.retain(|host| host.fingerprint != fingerprint);
            save_book(book_path, &updated)?;
            *current = updated;
            return Ok(());
        }
        Command::Disconnect => {
            if let Some(item) = worker {
                item.stop.store(true, Ordering::Release);
            }
            return Ok(());
        }
        Command::Input { generation, events } => {
            if let Some(item) = worker {
                let view = shared.lock().unwrap();
                if view.status.phase == "streaming" && view.status.generation == generation && events.len() <= 32 {
                    if let Err(mpsc::TrySendError::Full(_)) = item.input.try_send((generation, WorkerAction::Input(events))) {
                        item.stop.store(true, Ordering::Release);
                    }
                }
            }
            return Ok(());
        }
        Command::SelectDisplay { generation, index } => {
            if let Some(item) = worker {
                let status = &shared.lock().unwrap().status;
                if status.phase == "streaming" && status.generation == generation
                    && status.displays.iter().any(|display| display.index == index)
                {
                    let _ = item.input.try_send((generation, WorkerAction::SelectDisplay(index)));
                }
            }
            return Ok(());
        }
        Command::SendClipboard { generation, text } => {
            if let Some(item) = worker {
                let status = &shared.lock().unwrap().status;
                if status.phase == "streaming" && status.generation == generation && status.input {
                    let _ = item.input.try_send((generation, WorkerAction::SendClipboard(text)));
                }
            }
            return Ok(());
        }
        Command::Pointer { generation, x, y } => {
            if let Some(item) = worker {
                let view = shared.lock().unwrap();
                if view.status.phase == "streaming" && view.status.generation == generation {
                    *item.pointer.lock().unwrap() = Some((generation, x, y));
                }
            }
            return Ok(());
        }
        Command::ResetDecoder { generation } => {
            let mut view = shared.lock().unwrap();
            if view.status.generation == generation && matches!(view.status.phase, "waiting" | "streaming") {
                view.recover_decoder = true;
            }
            return Ok(());
        }
        _ => return Ok(()),
    };

    let stop = Arc::new(AtomicBool::new(false));
    let pointer = Arc::new(Mutex::new(None));
    let (input, inputs) = mpsc::sync_channel(32);
    let worker_stop = stop.clone();
    let worker_pointer = pointer.clone();
    let worker_state = shared.clone();
    let worker_book = book.clone();
    let path = book_path.clone();
    {
        let mut view = shared.lock().unwrap();
        view.status.generation += 1;
        view.status.host.clear();
        view.status.input = false;
        view.status.rtt_ms = None;
        view.frames.clear();
        view.waiting_for_keyframe = true;
        view.recover_decoder = false;
    }
    set_status(shared, "connecting", "正在连接电脑");
    let thread = thread::Builder::new()
        .name("strata-controller".into())
        .spawn(move || {
            if let Err(error) = run_session(
                target,
                &worker_state,
                &worker_book,
                &path,
                &worker_stop,
                inputs,
                &worker_pointer,
            ) {
                if worker_stop.load(Ordering::Acquire) && error.to_string() == "连接已取消" {
                    set_status(&worker_state, "idle", "连接已取消");
                } else {
                    set_status(&worker_state, "error", error.to_string());
                }
            }
        })?;
    *worker = Some(Worker {
        thread,
        stop,
        pointer,
        input,
    });
    Ok(())
}

fn run_session(
    target: Target,
    shared: &Shared,
    book: &Mutex<DeviceBook>,
    book_path: &PathBuf,
    stop: &AtomicBool,
    input: mpsc::Receiver<(u64, WorkerAction)>,
    pointer: &Mutex<Option<(u64, u16, u16)>>,
) -> Result<()> {
    let client_id = book.lock().unwrap().client_id.clone();
    let credential = match (&target.pin, &target.token) {
        (Some(pin), _) => Credential::Pin(pin),
        (None, Some(token)) => Credential::Token(token),
        _ => return Err(anyhow!("这台电脑需要重新配对")),
    };
    let identity = ConnectionIdentity {
        client_id: &client_id,
        client_name: "Strata Windows",
        platform: "windows",
        host_fingerprint: &target.fingerprint,
        pinned_host_identity: target.pinned_identity,
    };
    let mut client = connect_with_fallback(
        resolve_address(&target.address),
        identity,
        credential,
        target.relay_device_code.as_deref(),
        || stop.load(Ordering::Acquire),
        |notice| {
            if !stop.load(Ordering::Acquire) {
                set_status(shared, "waiting", notice);
            }
        },
    )?;
    let host = client.host_name().to_owned();
    let mut save_failed = false;
    if let Some(token) = client.pairing_token().or(target.token.as_deref()) {
        let mut current = book.lock().unwrap();
        let mut updated = current.clone();
        updated
            .hosts
            .retain(|item| item.fingerprint != target.fingerprint);
        updated.hosts.insert(
            0,
            SavedHost {
                name: host.clone(),
                address: target.address.clone(),
                fingerprint: target.fingerprint.clone(),
                identity: client.host_identity(),
                token: token.to_owned(),
                device_code: client.host_device_code().map(str::to_owned).or(target.known_device_code),
            },
        );
        updated.hosts.truncate(64);
        match save_book(book_path, &updated) {
            Ok(()) => *current = updated,
            Err(_) => save_failed = true,
        }
    }
    {
        let mut view = shared.lock().unwrap();
        view.status.host = host;
        view.status.input = client.allow_input();
        view.status.displays = client.displays().to_vec();
    }
    set_status(shared, "waiting", "已配对，等待远程画面");
    let (width, height, fps) = if target.high_quality {
        (1920, 1080, 60)
    } else {
        (1280, 720, 30)
    };
    client.start_with_audio(width, height, fps, true)?;
    let mut client = RecoverableStream::new(
        client, &target.address, identity, target.token.as_deref(),
        target.relay_device_code.as_deref(), (width, height, fps),
    );
    let mut generation = shared.lock().unwrap().status.generation;
    let mut presented = false;
    loop {
        if stop.load(Ordering::Acquire) {
            set_status(shared, "closing", "正在断开，等待电脑确认");
            let message = match client.close() {
                Ok(CloseOutcome::Confirmed) => "电脑已确认结束远控",
                Ok(CloseOutcome::AudioRestoreFailed) => "电脑已结束远控，音频设备未能还原",
                Ok(CloseOutcome::Unconfirmed) | Err(_) => "已结束本地会话，电脑未确认",
            };
            set_status(shared, "idle", message);
            return Ok(());
        }
        if std::mem::take(&mut shared.lock().unwrap().recover_decoder) {
            client.request_decoder_reset();
        }
        for (packet_generation, action) in input.try_iter().take(16) {
            if packet_generation != generation {
                continue;
            }
            match action {
                WorkerAction::Input(events) => client.send_input(&events)?,
                WorkerAction::SelectDisplay(index) => {
                    if let Err(error) = client.change_display(index) {
                        shared.lock().unwrap().status.message = error.to_string();
                    }
                }
                WorkerAction::SendClipboard(text) => {
                    if let Err(error) = client.send_clipboard(text) {
                        shared.lock().unwrap().status.message = error.to_string();
                    }
                }
            }
        }
        if let Some((packet_generation, x, y)) = pointer.lock().unwrap().take() {
            if packet_generation == generation {
                client.move_pointer(x, y)?;
            }
        }
        for event in client.poll()? {
            match event {
                StreamEvent::Started(format) => {
                    let mut view = shared.lock().unwrap();
                    view.status.audio = format.audio_codec == "pcm";
                    view.audio_frames.clear();
                    if format.first_video_frame_id.is_some() {
                        view.status.phase = "waiting";
                        view.status.message = "正在同步共享画面".into();
                        view.status.generation += 1;
                        generation = view.status.generation;
                        view.frames.clear();
                        view.waiting_for_keyframe = true;
                        view.recover_decoder = false;
                        presented = false;
                    }
                }
                StreamEvent::Frame(frame) => {
                    if !presented {
                        set_status(
                            shared,
                            "streaming",
                            if save_failed {
                                "已连接，配对记录保存失败"
                            } else {
                                "已连接"
                            },
                        );
                        presented = true;
                    }
                    push_frame(shared, frame);
                }
                StreamEvent::Clipboard(text) => {
                    let mut view = shared.lock().unwrap();
                    view.status.clipboard_available = true;
                    view.clipboard = Some(text);
                }
                StreamEvent::Audio(packet) => {
                    let mut view = shared.lock().unwrap();
                    if view.audio_frames.len() >= 24 { view.audio_frames.pop_front(); }
                    view.audio_frames.push_back(packet.data);
                }
                StreamEvent::CaptureWindows(_) | StreamEvent::PrivacyState(_) => {}
                StreamEvent::InputPermission(allowed) => {
                    shared.lock().unwrap().status.input = allowed
                }
                StreamEvent::Notice(message) => shared.lock().unwrap().status.message = message,
                StreamEvent::Rtt(rtt) => {
                    shared.lock().unwrap().status.rtt_ms = Some(rtt.as_millis() as u64)
                }
                StreamEvent::Recovering(message) => {
                    {
                        let mut view = shared.lock().unwrap();
                        view.status.phase = "recovering";
                        view.status.message = message.into();
                        view.status.generation += 1;
                        generation = view.status.generation;
                        view.status.input = false;
                        view.status.rtt_ms = None;
                        view.status.audio = false;
                        view.status.clipboard_available = false;
                        view.clipboard = None;
                        view.frames.clear();
                        view.audio_frames.clear();
                        view.waiting_for_keyframe = true;
                        view.recover_decoder = false;
                    }
                    *pointer.lock().unwrap() = None;
                    input.try_iter().for_each(drop);
                    presented = false;
                    let allowed = client.recover(
                        || stop.load(Ordering::Acquire),
                        |notice| set_status(shared, "recovering", notice),
                    )?;
                    shared.lock().unwrap().status.input = allowed;
                    set_status(shared, "waiting", "已重新连接，等待远程画面");
                }
                StreamEvent::HostClosed => {
                    set_status(shared, "idle", "电脑已结束远控");
                    return Ok(());
                }
                StreamEvent::SharingStopped => {
                    set_status(shared, "idle", "机主已停止屏幕共享");
                    return Ok(());
                }
                StreamEvent::LinkLost => return Err(anyhow!("与电脑失联，请重新连接")),
                StreamEvent::FirstFrameTimeout => {
                    let _ = client.close();
                    return Err(anyhow!("未收到远程画面，请检查被控端"));
                }
            }
        }
    }
}

fn set_status(shared: &Shared, phase: &'static str, message: impl Into<String>) {
    let mut view = shared.lock().unwrap();
    view.status.phase = phase;
    view.status.message = message.into();
    if matches!(phase, "idle" | "closing" | "error") {
        view.frames.clear();
        view.status.input = false;
        view.status.audio = false;
        view.audio_frames.clear();
        view.status.displays.clear();
        view.status.clipboard_available = false;
        view.clipboard = None;
    }
}

fn push_frame(shared: &Shared, frame: EncodedFrame) {
    let mut view = shared.lock().unwrap();
    if view.frames.len() >= 8 {
        view.frames.clear();
        view.waiting_for_keyframe = true;
        view.recover_decoder = true;
    }
    if frame.keyframe {
        view.waiting_for_keyframe = false;
    }
    if !view.waiting_for_keyframe {
        view.frames.push_back(frame);
    }
}

fn respond(
    request: Request<Vec<u8>>,
    shared: &Shared,
    book: &Mutex<DeviceBook>,
) -> Response<std::borrow::Cow<'static, [u8]>> {
    let (status, mime, bytes) = match (request.method().as_str(), request.uri().path()) {
        ("GET", "/") => (200, "text/html; charset=utf-8", HTML.as_bytes().to_vec()),
        ("GET", "/status") => {
            let status = shared.lock().unwrap().status.clone();
            let devices = public_devices(&book.lock().unwrap());
            (
                200,
                "application/json",
                serde_json::to_vec(&serde_json::json!({ "status": status, "devices": devices }))
                    .unwrap_or_default(),
            )
        }
        ("GET", "/clipboard") => {
            let requested = request.uri().query()
                .and_then(|query| query.strip_prefix("generation="))
                .and_then(|generation| generation.parse::<u64>().ok());
            let view = shared.lock().unwrap();
            if view.status.phase == "streaming" && requested == Some(view.status.generation) {
                (200, "application/json", serde_json::to_vec(&view.clipboard).unwrap_or_default())
            } else {
                (404, "application/json", b"null".to_vec())
            }
        }
        ("GET", "/audio") => {
            let requested = request.uri().query()
                .and_then(|query| query.strip_prefix("generation="))
                .and_then(|generation| generation.parse::<u64>().ok());
            let mut view = shared.lock().unwrap();
            let generation = view.status.generation;
            let mut bytes = generation.to_le_bytes().to_vec();
            if requested == Some(generation) {
                for frame in view.audio_frames.drain(..) { bytes.extend(frame); }
            }
            (200, "application/octet-stream", bytes)
        }
        ("GET", "/frames") => {
            let requested = request.uri().query()
                .and_then(|query| query.strip_prefix("generation="))
                .and_then(|value| value.parse::<u64>().ok());
            let (generation, frames) = {
                let mut view = shared.lock().unwrap();
                let generation = view.status.generation;
                let frames = if requested == Some(generation) {
                    std::mem::take(&mut view.frames)
                } else {
                    // A page still polling the old format must leave the new keyframe queued.
                    VecDeque::new()
                };
                (generation, frames)
            };
            let mut body = generation.to_le_bytes().to_vec();
            for frame in frames {
                body.push(u8::from(frame.keyframe));
                body.extend_from_slice(&frame.timestamp_us.to_le_bytes());
                body.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
                body.extend(frame.data);
            }
            (200, "application/octet-stream", body)
        }
        _ => (404, "text/plain", Vec::new()),
    };
    Response::builder().status(status)
        .header("Content-Type", mime)
        .header("Cache-Control", "no-store")
        .header("Content-Security-Policy", "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'")
        .body(std::borrow::Cow::Owned(bytes)).unwrap()
}

fn load_book(path: &PathBuf) -> Result<DeviceBook> {
    match std::fs::read_to_string(path) {
        Ok(data) => Ok(serde_json::from_slice(&unprotect_bytes_b64(&data)?)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DeviceBook {
            client_id: random_bytes::<16>()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            hosts: Vec::new(),
        }),
        Err(error) => Err(error.into()),
    }
}

fn save_book(path: &PathBuf, book: &DeviceBook) -> Result<()> {
    let directory = path.parent().ok_or_else(|| anyhow!("没有配对资料目录"))?;
    std::fs::create_dir_all(directory)?;
    let data = protect_bytes_b64(&serde_json::to_vec(book)?)?;
    let temp = path.with_extension(format!("{}.tmp", u64::from_le_bytes(random_bytes())));
    std::fs::write(&temp, data)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) struct GroupViewer {
    _webview: wry::WebView,
    _context: WebContext,
    pub window: tao::window::Window,
    group: Arc<crate::device_group::DeviceGroup>,
    session: String,
}

impl GroupViewer {
    pub fn close(self) {
        let payload = serde_json::json!({"session":self.session,"signal":{"type":"close"}});
        let _ = self.group.api("signal", &serde_json::to_vec(&payload).unwrap());
    }
}

pub(crate) fn open_group_viewer<T: 'static>(
    event_loop: &tao::event_loop::EventLoopWindowTarget<T>,
    group: Arc<crate::device_group::DeviceGroup>,
    session: &str,
) -> Result<GroupViewer> {
    let window = WindowBuilder::new()
        .with_title("Strata 叠境 · WebRTC 极速连接")
        .with_inner_size(LogicalSize::new(1100, 700))
        .with_min_inner_size(LogicalSize::new(560, 360))
        .build(event_loop)?;
    let mut context = WebContext::new(Some(crate::webview_data_dir("group-controller")));
    let access = group.clone();
    let url = format!("strata-webrtc://localhost/?session={session}");
    let webview = WebViewBuilder::with_web_context(&mut context)
        .with_https_scheme(true)
        .with_url(&url)
        .with_clipboard(true)
        .with_autoplay(true)
        .with_custom_protocol("strata-webrtc".into(), move |_id, request| {
            match (request.method().as_str(), request.uri().path()) {
                ("GET", "/") => Response::builder()
                    .header("Content-Type", "text/html; charset=utf-8")
                    .header("Cache-Control", "no-store")
                    .header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; media-src 'self' blob:")
                    .body(Cow::Borrowed(include_bytes!("group_controller.html").as_slice()))
                    .unwrap(),
                ("POST", path) if request.body().len() <= 262_144 => {
                    let result = path.strip_prefix("/api/group/").filter(|action| matches!(*action, "events" | "signal" | "proof" | "verify"))
                        .context("未知 WebRTC 请求")
                        .and_then(|action| {
                            let origin = request.headers().get("origin").and_then(|value| value.to_str().ok());
                            let mime = request.headers().get("content-type").and_then(|value| value.to_str().ok());
                            ensure!(origin.is_none_or(|origin| origin == "https://strata-webrtc.localhost") && mime == Some("application/json"), "无效 WebRTC 请求");
                            access.api(action, request.body())
                        });
                    crate::group_response(result)
                }
                _ => Response::builder().status(404).body(Cow::Borrowed([].as_slice())).unwrap(),
            }
        })
        .build(&window)?;
    Ok(GroupViewer { _webview: webview, _context: context, window, group, session: session.into() })
}
