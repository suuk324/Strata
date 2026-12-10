//! v5 Controller session runtime: Mode 1-7 transport + reliable control/bulk channels,
//! dedicated D3D11 decode/present thread, 240Hz cursor & 500ms HUD, WASAPI audio,
//! interactive PTY terminal, chunked SHA-256 file transfer, and clipboard bridge.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use lumadesk_proto::crypto::HostIdentity;
use lumadesk_proto::media::{CursorPosPacket, InputEvent};
use lumadesk_proto::signaling::{sanitize_worker_url, DEFAULT_EMQX_WSS_URL};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{GroupHubClient, HubCommand, HubEvent, Role as HubRole};
use strata_core::v5::assist::{connect_assist, AssistConnectConfig, AssistSignaling};
use strata_core::v5::lan::{connect_offline, resolve_manual, ControllerAuth, OfflinePeer};
use strata_core::v5::nat::{probe_default_nat, DirectPath, PunchCoordinator, LONG_PUNCH_WINDOW};
use strata_core::v5::relay::{
    classify_direct_path_kind, is_usb_socket_addr, ConnectionPath, HotUpgradeController,
    MigratingRoute, TransportEvent, TurnNode, TurnTransportRace,
};
use strata_core::v5::pacer::MAX_BURST_BYTES;
use strata_core::v5::session::{
    FULL_RANGE, HDR10, KEYFRAME, YUV444,
    CursorShape, Received, ReliableStream, Role as SessionRole, Route, Session, VideoFrame,
};
use strata_core::v5::signal::{
    Candidates, Mapping, NatProfile, PendingOffer, PunchUpdate, SessionClose, StreamMode,
    StreamProfile, V5Signal,
};
use strata_core::v5::udp::DualUdp;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use zeroize::Zeroizing;

use crate::audio::{AudioPlayback, MicCapture};
use crate::decoder::{DecoderStreamConfig, VideoDecoder};
use crate::input::{
    set_hook_active, set_hook_sink, write_win32_clipboard_png, write_win32_clipboard_text,
    ClipboardContent, InputSink, LowLevelKeyboardHook,
};
use crate::renderer::{create_video_d3d11_device, D3D11Renderer, VideoViewport};
use crate::window::{EmbeddedD3D11Window, PlayerWindowCallbacks};

const CHUNK_RAW_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct TurnConfig {
    pub custom: Option<TurnNodeSpec>,
    pub cloudflare: Option<TurnNodeSpec>,
    pub prefer_relay: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TurnNodeSpec {
    pub host: String,
    pub udp_port: u16,
    pub tcp_port: u16,
    pub tls_port: u16,
    pub username: String,
    pub credential: String,
}

impl TurnNodeSpec {
    fn to_node(&self) -> Option<TurnNode> {
        let mut node = TurnNode::standard(
            self.host.clone(),
            self.username.clone(),
            self.credential.clone(),
        );
        node.udp_port = self.udp_port;
        node.tcp_port = self.tcp_port;
        node.tls_port = self.tls_port;
        node.valid().then_some(node)
    }
}

#[derive(Clone)]
pub enum ConnectTarget {
    GroupDevice {
        secret_code: String,
        worker_url: String,
        local_device_id: String,
        peer_device_id: String,
        peer_name: String,
        peer_pubkey: [u8; 32],
        lan_addr: Option<SocketAddr>,
        headless: bool,
        allow_relay: bool,
        turn: Option<TurnConfig>,
        identity: HostIdentity,
        profile: StreamProfile,
    },
    Assist {
        device_code: String,
        pin: String,
        worker_url: String,
        signaling_mode: String,
        custom_signaling_url: String,
        require_direct: bool,
        headless: bool,
        turn: Option<TurnConfig>,
        identity: HostIdentity,
        profile: StreamProfile,
    },
    ManualDirect {
        endpoint: String,
        device_code: String,
        pin: String,
        peer_name: String,
        expected_pubkey: Option<[u8; 32]>,
        group_secret_code: Option<String>,
        local_device_id: String,
        headless: bool,
        identity: HostIdentity,
        profile: StreamProfile,
    },
}

impl ConnectTarget {
    pub fn peer_name(&self) -> &str {
        match self {
            Self::GroupDevice { peer_name, .. } | Self::ManualDirect { peer_name, .. } => peer_name,
            Self::Assist { device_code, .. } => device_code,
        }
    }

    pub fn is_headless(&self) -> bool {
        match self {
            Self::GroupDevice { headless, .. }
            | Self::Assist { headless, .. }
            | Self::ManualDirect { headless, .. } => *headless,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub file_name: String,
    pub direction: String, // "upload" | "download"
    pub total_size: u64,
    pub done_size: u64,
    pub completed: bool,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PlayerLiveState {
    pub connected: bool,
    pub connecting: bool,
    pub phase: String,
    pub message: String,
    pub detail: String,
    pub peer_name: String,
    pub headless: bool,
    pub route: String,
    pub backend: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub bitrate_kbps: u64,
    pub loss_pct: f64,
    pub fec_recovered: u64,
    pub nack_sent: u64,
    pub rfi_sent: u64,
    pub decode_ms: f64,
    pub present_ms: f64,
    pub hdr10: bool,
    pub yuv444: bool,
    pub full_range: bool,
    pub hud_enabled: bool,
    pub relative_mouse: bool,
    pub host_muted: bool,
    pub mic_enabled: bool,
    pub mic_state: String,
    pub mic_status_message: Option<String>,
    pub local_audio_muted: bool,
    pub privacy_mode: String,
    pub fullscreen: bool,
    pub scene_preset: String,
    pub capture_window_hwnd: Option<String>,
    pub capabilities: Option<Value>,
    pub sources: Option<Value>,
    pub host_state: Option<Value>,
    pub file_listings: HashMap<String, Value>,
    pub transfers: Vec<TransferProgress>,
    pub terminal_outputs: HashMap<String, Vec<String>>,
    pub terminal_statuses: HashMap<String, Value>,
    pub last_notice: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PlayerUiNotification {
    StateChanged,
    RevealBar,
    HideBar,
    EmergencyReleased,
    Disconnected(String),
}

/// Non-Send Win32 handles owned strictly by the UI thread that created the child window and hook.
pub struct PlayerUiOwner {
    embed: EmbeddedD3D11Window,
    _ll_hook: Option<LowLevelKeyboardHook>,
}

impl PlayerUiOwner {
    pub fn sync_parent_resize(&self, session: &PlayerSessionHandle) {
        let (w, h) = self.embed.sync_size();
        session.push_render_cmd(RenderCommand::Resize(w, h));
    }

    pub fn focus_surface(&self) {
        self.embed.focus_surface();
    }

    pub fn set_relative_mouse(&self, rel: bool) {
        self.embed.set_relative_mouse(rel);
    }

    pub fn set_fullscreen(&mut self, fs: bool) -> bool {
        self.embed.set_fullscreen(fs)
    }
}

#[derive(Debug)]
enum TransportCommand {
    SendInput(Vec<InputEvent>),
    SendMic(Vec<u8>),
    SendControl(Value),
    UploadFinished(String),
    SetHostClipboardText(String),
    SendClipboardImage(Vec<u8>),
    UploadFile { local_path: PathBuf, target_dir: Option<String> },
    DownloadFile { remote_path: String, save_path: PathBuf },
    Disconnect,
}

pub(crate) enum RenderCommand {
    Video(VideoFrame),
    CursorPos(CursorPosPacket),
    CursorShape(CursorShape),
    Resize(u32, u32),
    HudEnabled(bool),
    TopPill(bool),
    Shutdown,
}

struct RenderQueue {
    video: VecDeque<VideoFrame>,
    waiting_for_keyframe: bool,
    cmds: VecDeque<RenderCommand>,
    shutdown: bool,
}

pub struct PlayerSessionHandle {
    pub state: Arc<Mutex<PlayerLiveState>>,
    cmd_tx: mpsc::UnboundedSender<TransportCommand>,
    render_queue: Arc<(Mutex<RenderQueue>, Condvar)>,
    viewport: Arc<Mutex<VideoViewport>>,
    relative_mouse: Arc<AtomicBool>,
    ignore_clip_seq: Arc<AtomicU32>,
    child_hwnd_raw: AtomicIsize,
    on_notify: Arc<dyn Fn(PlayerUiNotification) + Send + Sync>,
    mic_capture: Mutex<Option<MicCapture>>,
    mic_generation: AtomicU64,
    audio_playback: Arc<Mutex<Option<AudioPlayback>>>,
    render_thread: Mutex<Option<JoinHandle<()>>>,
    net_thread: Mutex<Option<JoinHandle<()>>>,
    disconnect_requested: Arc<AtomicBool>,
}

impl PlayerSessionHandle {
    pub fn start(
        parent_hwnd: Option<HWND>,
        target: ConnectTarget,
        on_notify: Arc<dyn Fn(PlayerUiNotification) + Send + Sync>,
    ) -> Result<(Arc<Self>, Option<PlayerUiOwner>)> {
        let initial_name = target.peer_name().to_string();
        let headless = target.is_headless();

        let state = Arc::new(Mutex::new(PlayerLiveState {
            connected: false,
            connecting: true,
            phase: "connecting".into(),
            message: format!("正在连接 {initial_name}..."),
            peer_name: initial_name,
            headless,
            privacy_mode: "off".into(),
            scene_preset: "balanced".into(),
            ..Default::default()
        }));

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let render_queue = Arc::new((
            Mutex::new(RenderQueue {
                video: VecDeque::new(),
                waiting_for_keyframe: false,
                cmds: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let viewport = Arc::new(Mutex::new(VideoViewport::default()));
        let relative_mouse = Arc::new(AtomicBool::new(false));
        let ignore_clip_seq = Arc::new(AtomicU32::new(0));
        let audio_playback = Arc::new(Mutex::new(AudioPlayback::start(false).ok()));
        let disconnect_requested = Arc::new(AtomicBool::new(false));

        let handle = Arc::new(Self {
            state: state.clone(),
            cmd_tx,
            render_queue: render_queue.clone(),
            viewport: viewport.clone(),
            relative_mouse: relative_mouse.clone(),
            ignore_clip_seq,
            child_hwnd_raw: AtomicIsize::new(0),
            on_notify: on_notify.clone(),
            mic_capture: Mutex::new(None),
            mic_generation: AtomicU64::new(0),
            audio_playback: audio_playback.clone(),
            render_thread: Mutex::new(None),
            net_thread: Mutex::new(None),
            disconnect_requested: disconnect_requested.clone(),
        });

        let mut ui_owner = None;
        if !headless {
            if let Some(parent) = parent_hwnd {
                let cb: Arc<dyn PlayerWindowCallbacks> = handle.clone();
                let child = EmbeddedD3D11Window::create(parent, cb)?;
                let (w, h) = child.sync_size();
                let child_raw = child.child_hwnd.0 as isize;
                handle.child_hwnd_raw.store(child_raw, Ordering::Release);

                // Install global WH_KEYBOARD_LL on UI message-loop thread & register input sink
                set_hook_sink(Some(handle.clone()));
                let ll_hook = LowLevelKeyboardHook::install().ok();
                ui_owner = Some(PlayerUiOwner {
                    embed: child,
                    _ll_hook: ll_hook,
                });

                // Start dedicated D3D11 decode + present worker thread
                let r_handle = handle.clone();
                let r_notify = on_notify.clone();
                let rt = thread::Builder::new()
                    .name("strata-d3d11-render".into())
                    .spawn(move || {
                        run_render_loop(child_raw, w, h, r_handle, r_notify);
                    })
                    .context("Failed to spawn D3D11 render thread")?;
                *handle.render_thread.lock().unwrap() = Some(rt);
            }
        }

        let n_handle = handle.clone();
        let n_notify = on_notify;
        let nt = thread::Builder::new()
            .name("strata-v5-session".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let res = match rt {
                    Ok(rt) => rt.block_on(run_session_loop(target, cmd_rx, n_handle.clone(), n_notify.clone())),
                    Err(e) => Err(anyhow!("tokio init failed: {e}")),
                };
                let reason = {
                    let mut st = n_handle.state.lock().unwrap();
                    let cancelled = n_handle.disconnect_requested.load(Ordering::Acquire);
                    apply_session_exit_state(&mut st, res, cancelled)
                };
                n_notify(PlayerUiNotification::StateChanged);
                n_notify(PlayerUiNotification::Disconnected(reason));
            })
            .context("Failed to spawn v5 controller session thread")?;
        *handle.net_thread.lock().unwrap() = Some(nt);

        Ok((handle, ui_owner))
    }

    pub fn snapshot(&self) -> PlayerLiveState {
        self.state.lock().unwrap().clone()
    }

    pub(crate) fn push_render_cmd(&self, cmd: RenderCommand) {
        let (lock, cv) = &*self.render_queue;
        let mut q = lock.lock().unwrap();
        match cmd {
            RenderCommand::Video(frame) => {
                let keyframe = frame.metadata.flags & KEYFRAME != 0;
                if q.video.len() == 8 {
                    q.video.clear();
                    q.waiting_for_keyframe = true;
                    if !keyframe {
                        let _ = self.cmd_tx.send(TransportCommand::SendControl(json!({"type":"keyframe"})));
                    }
                }
                if keyframe {
                    q.waiting_for_keyframe = false;
                }
                if !q.waiting_for_keyframe {
                    q.video.push_back(frame);
                }
            }
            RenderCommand::CursorPos(pos) => {
                // Coalesce pending cursor moves to keep 240Hz latency near 0ms.
                q.cmds.retain(|c| !matches!(c, RenderCommand::CursorPos(_)));
                q.cmds.push_back(RenderCommand::CursorPos(pos));
            }
            other => q.cmds.push_back(other),
        }
        cv.notify_one();
    }

    pub fn send_control(&self, msg: Value) {
        if msg.get("type").and_then(|v| v.as_str()) == Some("quality") {
            let mut st = self.state.lock().unwrap();
            st.scene_preset = "balanced".to_string();
            if let Some(y) = msg.get("yuv444").and_then(|v| v.as_bool()) {
                st.yuv444 = y;
                if y {
                    st.hdr10 = false;
                }
            }
            if let Some(h) = msg.get("hdr10").and_then(|v| v.as_bool()) {
                st.hdr10 = h;
                if h {
                    st.yuv444 = false;
                }
            }
            if let Some(kbps) = msg.get("bitrate_kbps").and_then(|v| v.as_u64()) {
                st.bitrate_kbps = kbps;
            }
            if let Some(fps) = msg.get("fps").and_then(|v| v.as_f64()) {
                st.fps = fps;
            }
            if let Some(codec) = msg.get("codec").and_then(|v| v.as_str()) {
                st.codec = codec.to_ascii_uppercase();
            }
        }
        let _ = self.cmd_tx.send(TransportCommand::SendControl(msg));
    }

    pub fn apply_scene_preset(&self, preset: &str) {
        let next = {
            let current = &self.state.lock().unwrap().scene_preset;
            if preset != "balanced" && current == preset {
                "balanced"
            } else {
                preset
            }
        };
        let payload = scene_preset_quality_payload(next);
        if next == "game_120hz" {
            self.send_control(json!({"type": "game_ime_english"}));
        }
        {
            let mut st = self.state.lock().unwrap();
            st.scene_preset = next.to_string();
            st.yuv444 = next == "office_444";
            st.hdr10 = false;
        }
        let _ = self.cmd_tx.send(TransportCommand::SendControl(payload));
    }

    pub fn set_relative_mouse(&self, rel: bool) {
        self.relative_mouse.store(rel, Ordering::Release);
        self.state.lock().unwrap().relative_mouse = rel;
        crate::input::set_hook_relative_mouse(rel);
        let raw = self.child_hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            crate::input::clip_cursor_to_hwnd(HWND(raw as *mut _), rel);
        }
    }

    pub fn focus_surface(&self) {
        let raw = self.child_hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(HWND(raw as *mut _));
            }
            set_hook_active(true, true);
        }
    }

    pub fn set_fullscreen_state(&self, fs: bool) {
        self.state.lock().unwrap().fullscreen = fs;
    }

    pub fn set_hud_enabled(&self, enabled: bool) {
        self.state.lock().unwrap().hud_enabled = enabled;
        self.push_render_cmd(RenderCommand::HudEnabled(enabled));
    }

    pub fn set_top_pill_visible(&self, visible: bool) {
        self.push_render_cmd(RenderCommand::TopPill(visible));
    }

    pub fn set_local_audio_muted(&self, muted: bool) {
        self.state.lock().unwrap().local_audio_muted = muted;
        if let Some(ap) = self.audio_playback.lock().unwrap().as_ref() {
            ap.set_muted(muted);
        }
    }

    pub fn set_mic_enabled(&self, enabled: bool) {
        {
            let st = self.state.lock().unwrap();
            if st.mic_enabled == enabled {
                return;
            }
        }
        if !enabled {
            self.mic_capture.lock().unwrap().take();
            {
                let mut st = self.state.lock().unwrap();
                st.mic_enabled = false;
                st.mic_state = "paused".into();
                st.mic_status_message = None;
            }
            let gen = self.mic_generation.load(Ordering::Acquire);
            self.send_control(json!({"type": "mic_stop", "generation": gen}));
            (self.on_notify)(PlayerUiNotification::StateChanged);
            return;
        }

        let cmd_mic = self.cmd_tx.clone();
        match MicCapture::start(
            true,
            Arc::new(move |opus| {
                let _ = cmd_mic.send(TransportCommand::SendMic(opus.to_vec()));
            }),
        ) {
            Ok(mic) => {
                *self.mic_capture.lock().unwrap() = Some(mic);
                let gen = self.mic_generation.fetch_add(1, Ordering::AcqRel) + 1;
                {
                    let mut st = self.state.lock().unwrap();
                    st.mic_enabled = true;
                    st.mic_state = "connecting".into();
                    st.mic_status_message = None;
                }
                self.send_control(json!({"type": "mic_start", "generation": gen}));
            }
            Err(err) => {
                self.mic_capture.lock().unwrap().take();
                let mut st = self.state.lock().unwrap();
                st.mic_enabled = false;
                st.mic_state = "error".into();
                st.mic_status_message = Some(format!("打开本地麦克风失败：{err}"));
            }
        }
        (self.on_notify)(PlayerUiNotification::StateChanged);
    }

    pub fn upload_file(&self, local_path: PathBuf, target_dir: Option<String>) {
        let _ = self
            .cmd_tx
            .send(TransportCommand::UploadFile { local_path, target_dir });
    }

    pub fn download_file(&self, remote_path: String, save_path: PathBuf) {
        let _ = self
            .cmd_tx
            .send(TransportCommand::DownloadFile { remote_path, save_path });
    }

    pub fn disconnect(&self) {
        self.disconnect_requested.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(TransportCommand::Disconnect);
    }

    pub fn shutdown_and_join(&self) {
        self.disconnect();
        set_hook_active(false, false);
        set_hook_sink(None);
        {
            let (lock, cv) = &*self.render_queue;
            let mut q = lock.lock().unwrap();
            q.shutdown = true;
            q.cmds.push_back(RenderCommand::Shutdown);
            cv.notify_all();
        }
        if let Some(rt) = self.render_thread.lock().unwrap().take() {
            let _ = rt.join();
        }
        *self.mic_capture.lock().unwrap() = None;
        *self.audio_playback.lock().unwrap() = None;
        if let Some(nt) = self.net_thread.lock().unwrap().take() {
            let _ = nt.join();
        }
    }
}

impl InputSink for PlayerSessionHandle {
    fn on_input_events(&self, events: Vec<InputEvent>) {
        if !events.is_empty() {
            let _ = self.cmd_tx.send(TransportCommand::SendInput(events));
        }
    }

    fn on_emergency_release(&self) {
        self.set_relative_mouse(false);
        self.send_control(json!({"type": "release_input"}));
        (self.on_notify)(PlayerUiNotification::EmergencyReleased);
        (self.on_notify)(PlayerUiNotification::RevealBar);
    }

    fn on_focus_lost_release(&self, events: Vec<InputEvent>) {
        if !events.is_empty() {
            let _ = self.cmd_tx.send(TransportCommand::SendInput(events));
        }
        self.send_control(json!({"type": "release_input"}));
    }
}

impl PlayerWindowCallbacks for PlayerSessionHandle {
    fn on_resized(&self, width: u32, height: u32) {
        self.push_render_cmd(RenderCommand::Resize(width, height));
    }

    fn on_input(&self, events: Vec<InputEvent>) {
        let _ = self.cmd_tx.send(TransportCommand::SendInput(events));
    }

    fn on_clipboard_updated(&self) {
        let seq = crate::input::clipboard_seq();
        if seq != 0 && seq == self.ignore_clip_seq.load(Ordering::Acquire) {
            return;
        }
        match crate::input::read_win32_clipboard() {
            Some(ClipboardContent::Text(text)) => {
                let _ = self.cmd_tx.send(TransportCommand::SetHostClipboardText(text));
            }
            Some(ClipboardContent::PngImage(png)) => {
                let _ = self.cmd_tx.send(TransportCommand::SendClipboardImage(png));
            }
            None => {}
        }
    }

    fn on_reveal_bar(&self) {
        self.set_top_pill_visible(false);
        (self.on_notify)(PlayerUiNotification::RevealBar);
    }

    fn on_canvas_clicked(&self) {
        (self.on_notify)(PlayerUiNotification::HideBar);
    }

    fn current_viewport(&self) -> VideoViewport {
        *self.viewport.lock().unwrap()
    }

    fn relative_mouse_enabled(&self) -> bool {
        self.relative_mouse.load(Ordering::Acquire)
    }
}

fn run_render_loop(
    child_hwnd_raw: isize,
    init_w: u32,
    init_h: u32,
    handle: Arc<PlayerSessionHandle>,
    on_notify: Arc<dyn Fn(PlayerUiNotification) + Send + Sync>,
) {
    let hwnd = HWND(child_hwnd_raw as *mut _);
    let Ok(bundle) = create_video_d3d11_device() else {
        tracing::error!("Failed to initialize D3D11 video device for player");
        return;
    };
    let mut decoder = VideoDecoder::new(bundle.device.clone(), bundle.context.clone());
    let Ok(mut renderer) = D3D11Renderer::new(bundle.device, bundle.context, hwnd, init_w, init_h) else {
        tracing::error!("Failed to create D3D11 SwapChain3 renderer");
        return;
    };
    *handle.viewport.lock().unwrap() = renderer.viewport();

    let mut last_hud_tick = Instant::now();
    let mut frame_counter = 0u64;
    let mut fps_window_start = Instant::now();
    let mut measured_fps = 0.0f64;

    loop {
        let (pending_video, cmds, shutdown) = {
            let (lock, cv) = &*handle.render_queue;
            let mut q = lock.lock().unwrap();
            while q.video.is_empty() && q.cmds.is_empty() && !q.shutdown {
                let (ng, _) = cv.wait_timeout(q, Duration::from_millis(250)).unwrap();
                q = ng;
                if q.video.is_empty() && q.cmds.is_empty() && !q.shutdown {
                    break;
                }
            }
            let v = q.video.pop_front();
            let cmds: Vec<_> = q.cmds.drain(..).collect();
            (v, cmds, q.shutdown)
        };

        if shutdown {
            break;
        }

        let mut need_present = false;
        for cmd in cmds {
            match cmd {
                RenderCommand::CursorPos(pos) => {
                    renderer.update_cursor_pos(
                        pos.x_norm as f32 / 65535.0,
                        pos.y_norm as f32 / 65535.0,
                        pos.shape_id != 0,
                        pos.shape_id as u64,
                    );
                    need_present = true;
                }
                RenderCommand::CursorShape(shape) => {
                    let _ = renderer.upload_cursor_shape(&shape);
                    need_present = true;
                }
                RenderCommand::Resize(w, h) => {
                    let _ = renderer.resize(w, h);
                    *handle.viewport.lock().unwrap() = renderer.viewport();
                    need_present = true;
                }
                RenderCommand::HudEnabled(en) => {
                    renderer.set_hud_enabled(en);
                    need_present = true;
                }
                RenderCommand::TopPill(v) => {
                    renderer.set_top_pill_visible(v);
                    need_present = true;
                }
                RenderCommand::Shutdown => return,
                RenderCommand::Video(_) => {}
            }
        }

        if let Some(vf) = pending_video {
            let meta = vf.metadata;
            let cfg = DecoderStreamConfig {
                codec: meta.codec,
                width: u32::from(meta.width),
                height: u32::from(meta.height),
                hdr10: (meta.flags & HDR10) != 0,
                yuv444: (meta.flags & YUV444) != 0,
                full_range: (meta.flags & FULL_RANGE) != 0,
                allow_nvdec: true,
            };
            let is_kf = (meta.flags & KEYFRAME) != 0;
            match decoder.decode_frame(cfg, &vf.bytes, is_kf, meta.pts_us) {
                Ok(Some(decoded)) => {
                    let decode_ms = decoded.decode_us as f64 / 1000.0;
                    let backend = decoded.backend;
                    let dw = decoded.width;
                    let dh = decoded.height;
                    let hdr = decoded.hdr10;
                    let yuv444 = decoded.yuv444;
                    let fr = decoded.full_range;
                    if let Err(e) = renderer.render_decoded_frame(&decoded) {
                        tracing::debug!("render_decoded_frame error: {e:#}");
                    } else {
                        frame_counter += 1;
                        let elapsed = fps_window_start.elapsed().as_secs_f64();
                        if elapsed >= 0.5 {
                            measured_fps = frame_counter as f64 / elapsed;
                            frame_counter = 0;
                            fps_window_start = Instant::now();
                        }
                        let present_ms = renderer.last_present_us as f64 / 1000.0;
                        *handle.viewport.lock().unwrap() = renderer.viewport();
                        let mut st = handle.state.lock().unwrap();
                        st.backend = backend.to_string();
                        st.codec = format!("{:?}", meta.codec);
                        st.width = dw;
                        st.height = dh;
                        if measured_fps > 0.0 {
                            st.fps = measured_fps;
                        }
                        st.decode_ms = decode_ms;
                        st.present_ms = present_ms;
                        st.hdr10 = hdr;
                        st.yuv444 = yuv444;
                        st.full_range = fr;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!("decode_frame error: {e:#}");
                    let _ = handle.cmd_tx.send(TransportCommand::SendControl(json!({"type": "keyframe"})));
                }
            }
        } else if need_present {
            let _ = renderer.present_cached();
            *handle.viewport.lock().unwrap() = renderer.viewport();
        }

        // Update 500ms real HUD text overlay
        if last_hud_tick.elapsed() >= Duration::from_millis(500) {
            last_hud_tick = Instant::now();
            let st = handle.state.lock().unwrap().clone();
            if st.hud_enabled && st.width > 0 {
                let hud = format!(
                    "{} ({}) · {}×{}@{:.0}fps{}\nRTT {:.1}ms · 解码 {:.2}ms · 呈现 {:.2}ms · {:.1}Mbps · 丢包 {:.2}%",
                    st.backend,
                    st.route,
                    st.width,
                    st.height,
                    st.fps,
                    if st.hdr10 { " HDR10" } else if st.yuv444 { " 4:4:4" } else { "" },
                    st.rtt_ms,
                    st.decode_ms,
                    st.present_ms,
                    st.bitrate_kbps as f64 / 1000.0,
                    st.loss_pct,
                );
                renderer.update_hud_text(&hud);
            }
            on_notify(PlayerUiNotification::StateChanged);
        }
    }
}

async fn run_session_loop(
    target: ConnectTarget,
    mut cmd_rx: mpsc::UnboundedReceiver<TransportCommand>,
    handle: Arc<PlayerSessionHandle>,
    on_notify: Arc<dyn Fn(PlayerUiNotification) + Send + Sync>,
) -> Result<String> {
    let mut established = establish_v5_session(&target).await?;

    {
        let mut st = handle.state.lock().unwrap();
        st.connected = true;
        st.connecting = false;
        st.phase = if target.is_headless() { "headless" } else { "streaming" }.into();
        st.message = format!("已连接 {}", target.peer_name());
        st.route = route_label(&established.route);
    }
    on_notify(PlayerUiNotification::StateChanged);

    // Ask host for initial sources list & request keyframe cleanly if video mode
    let send_ctrl_json = |session: &mut Session, val: &Value| {
        if let Ok(bytes) = serde_json::to_vec(val) {
            let stream = match val.get("type").and_then(Value::as_str).unwrap_or_default() {
                "image_clipboard" | "thumbnail" | "thumbnail_req" | "thumbnail_resp" => ReliableStream::Bulk,
                kind if kind.starts_with("file_") => ReliableStream::Bulk,
                _ => ReliableStream::Control,
            };
            let _ = session.queue_reliable(stream, &bytes);
        }
    };
    send_ctrl_json(&mut established.session, &json!({"type": "sources"}));
    if !target.is_headless() {
        send_ctrl_json(&mut established.session, &json!({"type": "keyframe"}));
    }

    let mut incoming_images: HashMap<String, (usize, Vec<Option<Vec<u8>>>)> = HashMap::new();
    let mut active_upload = None;
    let mut active_downloads: HashMap<String, DownloadWriter> = HashMap::new();

    let mut keepalive_tick = tokio::time::interval(Duration::from_millis(250));
    let mut poll_tick = tokio::time::interval(Duration::from_millis(8));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_peer_rx = Instant::now();
    let mut pending_upgrade: Option<DirectPath> = None;
    let mut route_drain_seen = false;
    let mut upgrade_switched = false;
    let mut upgrade_deadline: Option<tokio::time::Instant> = None;

    let disconnect_reason = loop {
        if handle.disconnect_requested.load(Ordering::Acquire) {
            send_ctrl_json(&mut established.session, &json!({"type": "disconnect"}));
            flush_session_outbound(&mut established, &handle).await;
            break "已主动断开远程连接".to_string();
        }
        if !upgrade_switched {
            if let Some(due) = upgrade_deadline {
                if tokio::time::Instant::now() >= due {
                    upgrade_deadline = None;
                    if let Some(direct) = pending_upgrade.take() {
                        upgrade_switched = true;
                        established.route.switch_and_release(direct, &mut established.session);
                        handle.state.lock().unwrap().route = route_label(&established.route);
                    }
                }
            }
        }
        if Instant::now().saturating_duration_since(last_peer_rx.max(established.session.last_rx_at()))
            >= Duration::from_secs(15)
        {
            break "与电脑的连接已中断（超时无响应）".to_string();
        }

        flush_session_outbound(&mut established, &handle).await;

        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break "本地会话已关闭".into(); };
                match cmd {
                    TransportCommand::Disconnect => {
                        send_ctrl_json(&mut established.session, &json!({"type": "disconnect"}));
                        flush_session_outbound(&mut established, &handle).await;
                        break "已主动断开远程连接".into();
                    }
                    TransportCommand::SendInput(events) => {
                        if let Ok(pkt) = established.session.send_input(&events) {
                            let _ = established.route.send(pkt).await;
                        }
                    }
                    TransportCommand::SendMic(opus) => {
                        if let Ok(pkt) = established.session.send_microphone(&opus) {
                            let _ = established.route.send(pkt).await;
                        }
                    }
                    TransportCommand::SendControl(val) => {
                        send_ctrl_json(&mut established.session, &val);
                    }
                    TransportCommand::SetHostClipboardText(text) => {
                        send_ctrl_json(&mut established.session, &json!({"type": "set_clipboard", "text": text}));
                    }
                    TransportCommand::SendClipboardImage(png) => {
                        let id = Uuid::new_v4().simple().to_string();
                        let chunks: Vec<&[u8]> = png.chunks(96 * 1024).collect();
                        let total = chunks.len().max(1);
                        for (idx, chunk) in chunks.into_iter().enumerate() {
                            let msg = json!({
                                "type": "image_clipboard",
                                "id": id,
                                "index": idx,
                                "total": total,
                                "data_b64": B64.encode(chunk),
                            });
                            if let Ok(b) = serde_json::to_vec(&msg) {
                                let _ = established.session.queue_reliable(ReliableStream::Bulk, &b);
                            }
                        }
                    }
                    TransportCommand::UploadFile { local_path, target_dir } => {
                        if active_upload.is_some() {
                            continue;
                        }
                        let transfer_id = Uuid::new_v4().simple().to_string();
                        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Value>();
                        active_upload = Some((transfer_id.clone(), reply_tx));
                        let tx = handle.cmd_tx.clone();
                        let st = handle.state.clone();
                        let on_n = on_notify.clone();
                        tokio::task::spawn_blocking(move || {
                            let outcome = stream_upload_file(
                                &local_path, target_dir.as_deref(), &transfer_id, &tx, &reply_rx, &st,
                            );
                            if let Err(error) = outcome {
                                let mut state = st.lock().unwrap();
                                if let Some(progress) = state.transfers.iter_mut()
                                    .find(|entry| entry.transfer_id == transfer_id)
                                {
                                    progress.completed = true;
                                    progress.ok = false;
                                    progress.error = Some(error.to_string());
                                }
                                tracing::warn!("File upload failed: {error:#}");
                            }
                            let _ = tx.send(TransportCommand::UploadFinished(transfer_id));
                            on_n(PlayerUiNotification::StateChanged);
                        });
                    }
                    TransportCommand::UploadFinished(id) => {
                        if active_upload.as_ref().is_some_and(|(active, _)| *active == id) {
                            active_upload = None;
                        }
                    }
                    TransportCommand::DownloadFile { remote_path, save_path } => {
                        let transfer_id = Uuid::new_v4().simple().to_string();
                        let file_name = Path::new(&remote_path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "download.bin".into());
                        let mut temp_name = save_path.as_os_str().to_os_string();
                        temp_name.push(format!(".strata-part.{transfer_id}"));
                        let tmp_path = PathBuf::from(temp_name);
                        if let Ok(file) = File::options().write(true).create_new(true).open(&tmp_path) {
                            active_downloads.insert(transfer_id.clone(), DownloadWriter {
                                save_path,
                                tmp_path,
                                file: Some(file),
                                error: None,
                                hasher: Sha256::new(),
                                received: 0,
                                total: 0,
                            });
                            update_transfer(&handle.state, TransferProgress {
                                transfer_id: transfer_id.clone(),
                                file_name,
                                direction: "download".into(),
                                total_size: 0,
                                done_size: 0,
                                completed: false,
                                ok: false,
                                error: None,
                            });
                            let req = json!({
                                "type": "file_download_req",
                                "transfer_id": transfer_id,
                                "remote_path": remote_path,
                                "offset": 0
                            });
                            if let Ok(b) = serde_json::to_vec(&req) {
                                let _ = established.session.queue_reliable(ReliableStream::Bulk, &b);
                            }
                        }
                    }
                }
            }
            recv = established.route.recv_session(&mut established.session) => {
                match recv {
                    Ok(TransportEvent::Session(Received::Video(frame))) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        handle.push_render_cmd(RenderCommand::Video(frame));
                    }
                    Ok(TransportEvent::Session(Received::Audio(frames))) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        if let Some(ap) = handle.audio_playback.lock().unwrap().as_mut() {
                            for f in &frames {
                                ap.push_opus_frame(f);
                            }
                        }
                    }
                    Ok(TransportEvent::Session(Received::Cursor(pos))) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        handle.push_render_cmd(RenderCommand::CursorPos(pos));
                    }
                    Ok(TransportEvent::Session(Received::CursorShape(shape))) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        handle.push_render_cmd(RenderCommand::CursorShape(shape));
                    }
                    Ok(TransportEvent::Session(Received::Reliable(ReliableStream::Control | ReliableStream::Bulk, messages))) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        for raw in messages {
                            if let Ok(msg) = serde_json::from_slice::<Value>(&raw) {
                                if msg.get("type").and_then(|v| v.as_str()) == Some("route_drain") {
                                    route_drain_seen = true;
                                }
                                if let Some((id, reply)) = &active_upload {
                                    if msg["transfer_id"] == id.as_str()
                                        && matches!(msg["type"].as_str(), Some("file_chunk_ack" | "file_complete"))
                                    {
                                        let _ = reply.send(msg);
                                        continue;
                                    }
                                }
                                if let Some(reason) = handle_host_json_message(
                                    &msg,
                                    &handle,
                                    &mut established.session,
                                    &mut incoming_images,
                                    &mut active_downloads,
                                    &on_notify,
                                ) {
                                    return Ok(reason);
                                }
                                if route_drain_seen && !upgrade_switched {
                                    flush_session_outbound(&mut established, &handle).await;
                                    if let Some(direct) = pending_upgrade.take() {
                                        upgrade_switched = true;
                                        upgrade_deadline = None;
                                        established.route.switch_and_release(direct, &mut established.session);
                                        handle.state.lock().unwrap().route = route_label(&established.route);
                                    }
                                }
                            }
                        }
                    }
                    Ok(TransportEvent::Session(Received::Realtime(lumadesk_proto::media::UdpChannel::SessionClose, payload))) => {
                        if payload == b"taken_over" {
                            break "连接已被设备空间内其他设备接管".to_string();
                        }
                        break "远端主机已断开会话".to_string();
                    }
                    Ok(TransportEvent::RoundTrip(rtt)) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                        handle.state.lock().unwrap().rtt_ms = rtt.as_secs_f64() * 1000.0;
                    }
                    Ok(_) => {
                        last_peer_rx = Instant::now().max(established.session.last_rx_at());
                    }
                    Err(e) => break format!("传输通道中断：{e:#}"),
                }
            }
            changed = async {
                if let Some(rx) = established.upgrade_rx.as_mut() {
                    rx.changed().await
                } else {
                    std::future::pending().await
                }
            }, if !upgrade_switched && established.upgrade_rx.is_some() => {
                if changed.is_ok() {
                    let path = established.upgrade_rx.as_ref().and_then(|rx| rx.borrow().clone());
                    if let Some(direct) = path {
                        if route_drain_seen {
                            upgrade_switched = true;
                            upgrade_deadline = None;
                            established.route.switch_and_release(direct, &mut established.session);
                            handle.state.lock().unwrap().route = route_label(&established.route);
                        } else {
                            pending_upgrade = Some(direct);
                            upgrade_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(800));
                        }
                    }
                }
            }
            _ = poll_tick.tick() => {}
            _ = keepalive_tick.tick() => {
                send_ctrl_json(&mut established.session, &json!({"type": "input_keepalive"}));
            }
        }
    };

    if let Some(job) = established.upgrade_job.take() {
        job.abort();
    }
    if let Some(mut hub) = established.hub.take() {
        let close = V5Signal::SessionClose(SessionClose {
            session_id: established.session_id,
            reason: "controller_disconnect".into(),
        });
        let _ = hub.send_signal(&close).await;
    }

    Ok(disconnect_reason)
}

async fn flush_session_outbound(est: &mut EstablishedController, handle: &Arc<PlayerSessionHandle>) {
    let now = Instant::now();
    if let Ok(out) = est.session.poll_runtime(now, MAX_BURST_BYTES, MAX_BURST_BYTES) {
        if let Some(t) = out.telemetry {
            let mut st = handle.state.lock().unwrap();
            st.fec_recovered = t.fec_recovered;
            st.nack_sent = t.nack_sent;
            st.rfi_sent = t.rfi_sent;
        }
        for pkt in out.datagrams {
            let _ = est.route.send(pkt.bytes).await;
        }
    }
}

struct DownloadWriter {
    save_path: PathBuf,
    tmp_path: PathBuf,
    file: Option<File>,
    error: Option<String>,
    hasher: Sha256,
    received: u64,
    total: u64,
}

impl Drop for DownloadWriter {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.tmp_path);
    }
}

fn handle_host_json_message(
    msg: &Value,
    handle: &Arc<PlayerSessionHandle>,
    session: &mut Session,
    incoming_images: &mut HashMap<String, (usize, Vec<Option<Vec<u8>>>)>,
    active_downloads: &mut HashMap<String, DownloadWriter>,
    on_notify: &Arc<dyn Fn(PlayerUiNotification) + Send + Sync>,
) -> Option<String> {
    let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "format" | "stream_started" => {
            let mut st = handle.state.lock().unwrap();
            if let Some(w) = msg.get("width").and_then(|v| v.as_u64()) {
                if w > 0 {
                    st.width = w as u32;
                }
            }
            if let Some(h) = msg.get("height").and_then(|v| v.as_u64()) {
                if h > 0 {
                    st.height = h as u32;
                }
            }
            if let Some(fps) = msg.get("fps").and_then(|v| v.as_f64()) {
                if fps > 0.0 {
                    st.fps = fps;
                }
            }
            if let Some(codec) = msg.get("codec").and_then(|v| v.as_str()) {
                if !codec.is_empty() {
                    st.codec = codec.to_ascii_uppercase();
                }
            }
            if let Some(kbps) = msg.get("bitrate_kbps").and_then(|v| v.as_u64()) {
                if kbps > 0 {
                    st.bitrate_kbps = kbps;
                }
            }
            if let Some(y) = msg.get("yuv444").and_then(|v| v.as_bool()) {
                st.yuv444 = y;
            }
            if let Some(h) = msg.get("hdr10").and_then(|v| v.as_bool()) {
                st.hdr10 = h;
            }
            if let Some(wh) = msg.get("window_hwnd") {
                st.capture_window_hwnd = wh
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| wh.as_u64().map(|v| v.to_string()));
            }
            drop(st);
            on_notify(PlayerUiNotification::StateChanged);
        }
        "capabilities" => {
            handle.state.lock().unwrap().capabilities = Some(msg.clone());
            on_notify(PlayerUiNotification::StateChanged);
        }
        "host_state" => {
            let mut st = handle.state.lock().unwrap();
            st.host_state = Some(msg.clone());
            if let Some(pm) = msg.get("privacy_mode").and_then(|v| v.as_str()) {
                st.privacy_mode = pm.to_string();
            }
            if let Some(m) = msg.get("host_mute_enabled").and_then(|v| v.as_bool()) {
                st.host_muted = m;
            }
            drop(st);
            on_notify(PlayerUiNotification::StateChanged);
        }
        "sources" => {
            handle.state.lock().unwrap().sources = Some(msg.clone());
            on_notify(PlayerUiNotification::StateChanged);
        }
        "privacy" => {
            if let Some(mode) = msg.get("mode").and_then(|v| v.as_str()) {
                handle.state.lock().unwrap().privacy_mode = mode.to_string();
                on_notify(PlayerUiNotification::StateChanged);
            }
        }
        "host_mute" => {
            if let Some(m) = msg.get("muted").and_then(|v| v.as_bool()) {
                handle.state.lock().unwrap().host_muted = m;
                on_notify(PlayerUiNotification::StateChanged);
            }
        }
        "telemetry" => {
            let mut st = handle.state.lock().unwrap();
            if st.route.is_empty() {
                if let Some(r) = msg.get("route").and_then(|v| v.as_str()) {
                    st.route = match r {
                        "Lan" => "LAN 直连",
                        "Relay" => "TURN 中继",
                        _ => "P2P 直连",
                    }
                    .to_string();
                }
            }
            if let Some(v) = msg.get("rtt_ms").and_then(|v| v.as_f64()) {
                st.rtt_ms = v;
            }
            if let Some(v) = msg.get("jitter_ms").and_then(|v| v.as_f64()) {
                st.jitter_ms = v;
            }
            if let Some(v) = msg.get("bitrate_kbps").and_then(|v| v.as_u64()) {
                st.bitrate_kbps = v;
            }
            if let Some(v) = msg.get("loss_pct").and_then(|v| v.as_f64()) {
                st.loss_pct = v;
            }
            if let Some(v) = msg.get("fec_recovered").and_then(|v| v.as_u64()) {
                st.fec_recovered = v;
            }
            if let Some(v) = msg.get("nack_sent").and_then(|v| v.as_u64()) {
                st.nack_sent = v;
            }
            if let Some(v) = msg.get("rfi_sent").and_then(|v| v.as_u64()) {
                st.rfi_sent = v;
            }
        }
        "clipboard" => {
            if let Some(text) = msg.get("text").and_then(|v| v.as_str()) {
                if let Ok(seq) = write_win32_clipboard_text(text) {
                    handle.ignore_clip_seq.store(seq, Ordering::Release);
                }
            }
        }
        "image_clipboard" => {
            let id = msg.get("id").and_then(|v| v.as_str())?.to_string();
            let idx = msg.get("index").and_then(|v| v.as_u64())? as usize;
            let total = msg.get("total").and_then(|v| v.as_u64())? as usize;
            let b64 = msg.get("data_b64").and_then(|v| v.as_str())?;
            if total == 0 || total > 512 || idx >= total {
                return None;
            }
            let Ok(bytes) = B64.decode(b64) else {
                return None;
            };
            let entry = incoming_images
                .entry(id.clone())
                .or_insert_with(|| (0, vec![None; total]));
            if entry.1.len() == total && entry.1[idx].is_none() {
                entry.1[idx] = Some(bytes);
                entry.0 += 1;
            }
            if entry.0 == entry.1.len() {
                if let Some((_, parts)) = incoming_images.remove(&id) {
                    let full: Vec<u8> = parts.into_iter().flatten().flatten().collect();
                    if let Ok(seq) = write_win32_clipboard_png(&full) {
                        handle.ignore_clip_seq.store(seq, Ordering::Release);
                    }
                }
            }
        }
        "file_list_resp" => {
            let path = msg
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            handle.state.lock().unwrap().file_listings.insert(path, msg.clone());
            on_notify(PlayerUiNotification::StateChanged);
        }
        "file_chunk" => {
            let id = msg.get("transfer_id").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(dw) = active_downloads.get_mut(id) {
                if let Some(b64) = msg.get("data_b64").and_then(|v| v.as_str()) {
                    if let Ok(bytes) = B64.decode(b64) {
                        if dw.error.is_some() {
                            return None;
                        }
                        if msg.get("offset").and_then(Value::as_u64) != Some(dw.received) {
                            dw.error = Some("下载分块偏移不连续".into());
                            return None;
                        }
                        if let Err(error) = dw.file.as_mut().unwrap().write_all(&bytes) {
                            dw.error = Some(error.to_string());
                            return None;
                        }
                        dw.hasher.update(&bytes);
                        dw.received += bytes.len() as u64;
                        if let Some(tot) = msg.get("total_size").and_then(|v| v.as_u64()) {
                            dw.total = tot;
                        }
                        update_transfer(
                            &handle.state,
                            TransferProgress {
                                transfer_id: id.to_string(),
                                file_name: dw
                                    .save_path
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                                direction: "download".into(),
                                total_size: dw.total,
                                done_size: dw.received,
                                completed: false,
                                ok: false,
                                error: None,
                            },
                        );
                    }
                }
            }
        }
        "file_complete" => {
            let id = msg.get("transfer_id").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(mut dw) = active_downloads.remove(id) {
                let digest = hex::encode(dw.hasher.clone().finalize());
                let expected = msg.get("sha256_hex").and_then(Value::as_str).unwrap_or("");
                let remote_ok = msg.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let error = dw.error.take().or_else(|| {
                    let result = (|| -> Result<()> {
                        anyhow::ensure!(remote_ok
                            && msg.get("total_size").and_then(Value::as_u64) == Some(dw.received)
                            && expected.eq_ignore_ascii_case(&digest),
                            "文件校验失败或远端传输中止");
                        let mut file = dw.file.take().unwrap();
                        file.flush()?;
                        drop(file);
                        std::fs::rename(&dw.tmp_path, &dw.save_path)?;
                        Ok(())
                    })();
                    result.err().map(|err| err.to_string())
                });
                let ok = error.is_none();
                update_transfer(
                    &handle.state,
                    TransferProgress {
                        transfer_id: id.to_string(),
                        file_name: dw
                            .save_path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        direction: "download".into(),
                        total_size: dw.received,
                        done_size: dw.received,
                        completed: true,
                        ok,
                        error,
                    },
                );
                on_notify(PlayerUiNotification::StateChanged);
            }
        }
        "terminal_data" => {
            let tid = msg
                .get("term_id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_else(|| "default".to_string());
            if let Some(b64) = msg.get("data_b64").and_then(|v| v.as_str()) {
                if let Ok(bytes) = B64.decode(b64) {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    let mut st = handle.state.lock().unwrap();
                    let entry = st.terminal_outputs.entry(tid).or_default();
                    entry.push(text);
                    if entry.len() > 256 {
                        let drain = entry.len() - 256;
                        entry.drain(..drain);
                    }
                    drop(st);
                    on_notify(PlayerUiNotification::StateChanged);
                }
            }
        }
        "terminal_status" => {
            let tid = msg
                .get("term_id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_else(|| "default".to_string());
            let mut st = handle.state.lock().unwrap();
            st.terminal_statuses.insert(tid, msg.clone());
            if let Some(m) = msg.get("message").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                st.last_notice = Some(m.to_string());
            }
            drop(st);
            on_notify(PlayerUiNotification::StateChanged);
        }
        "mic_status" => {
            let state_str = msg
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let message = msg
                .get("message")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let msg_gen = msg.get("generation").and_then(|v| v.as_u64()).unwrap_or(0);
            let cur_gen = handle.mic_generation.load(Ordering::Acquire);
            if msg_gen == 0 || msg_gen == cur_gen {
                let is_fatal_off = matches!(
                    state_str.as_str(),
                    "disabled" | "no_device" | "unavailable"
                );
                if is_fatal_off {
                    handle.mic_capture.lock().unwrap().take();
                }
                let mut st = handle.state.lock().unwrap();
                if is_fatal_off {
                    st.mic_enabled = false;
                }
                if !state_str.is_empty() {
                    st.mic_state = state_str;
                }
                st.mic_status_message = message;
                drop(st);
                on_notify(PlayerUiNotification::StateChanged);
            }
        }
        "notice" => {
            if let Some(m) = msg.get("message").and_then(|v| v.as_str()) {
                handle.state.lock().unwrap().last_notice = Some(m.to_string());
                on_notify(PlayerUiNotification::StateChanged);
            }
        }
        "route_drain" => {
            if let Some(sid) = msg.get("session_id") {
                if let Ok(b) = serde_json::to_vec(&json!({"type": "route_drained", "session_id": sid})) {
                    let _ = session.queue_reliable(ReliableStream::Control, &b);
                }
            }
        }
        "session_taken_over" => {
            let reason = msg
                .get("reason")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("连接已被设备空间内其他设备接管")
                .to_string();
            return Some(reason);
        }
        "disconnected_ack" => {
            return Some("远端主机已断开会话".into());
        }
        _ => {}
    }
    None
}

fn update_transfer(state: &Arc<Mutex<PlayerLiveState>>, tp: TransferProgress) {
    let mut st = state.lock().unwrap();
    if let Some(existing) = st.transfers.iter_mut().find(|t| t.transfer_id == tp.transfer_id) {
        *existing = tp;
    } else {
        st.transfers.push(tp);
    }
}

fn stream_upload_file(
    local_path: &Path,
    target_dir: Option<&str>,
    transfer_id: &str,
    cmd_tx: &mpsc::UnboundedSender<TransportCommand>,
    replies: &std::sync::mpsc::Receiver<Value>,
    state: &Arc<Mutex<PlayerLiveState>>,
) -> Result<()> {
    let mut file = File::open(local_path).context("Cannot open local file to upload")?;
    let total_size = file.metadata()?.len();
    let file_name = local_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow!("Invalid file name"))?;
    update_transfer(state, TransferProgress {
        transfer_id: transfer_id.into(),
        file_name: file_name.clone(),
        direction: "upload".into(),
        total_size,
        done_size: 0,
        completed: false,
        ok: false,
        error: None,
    });
    let wait = |expected_type: &str, offset: u64| -> Result<()> {
        let reply = replies.recv_timeout(Duration::from_secs(12))
            .context("上传等待远端确认超时或连接已断开")?;
        if reply["type"] == "file_complete" && reply["ok"] != true {
            anyhow::bail!("{}", reply["error"].as_str().unwrap_or("远端拒绝上传"));
        }
        anyhow::ensure!(reply["type"] == expected_type
            && (expected_type == "file_complete" || reply["offset"].as_u64() == Some(offset)),
            "上传确认与请求不匹配");
        Ok(())
    };

    let init = json!({
        "type": "file_upload_init",
        "transfer_id": transfer_id,
        "file_name": file_name,
        "target_dir": target_dir,
        "total_size": total_size,
        "offset": 0,
    });
    cmd_tx.send(TransportCommand::SendControl(init))?;
    wait("file_chunk_ack", 0)?;

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_RAW_BYTES];
    let mut offset = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        let chunk = json!({
            "type": "file_chunk",
            "transfer_id": transfer_id,
            "offset": offset,
            "data_b64": B64.encode(&buf[..n]),
        });
        cmd_tx.send(TransportCommand::SendControl(chunk))?;
        wait("file_chunk_ack", offset)?;
        offset += n as u64;
        update_transfer(
            state,
            TransferProgress {
                transfer_id: transfer_id.into(),
                file_name: file_name.clone(),
                direction: "upload".into(),
                total_size,
                done_size: offset,
                completed: false,
                ok: false,
                error: None,
            },
        );
    }

    let sha256_hex = hex::encode(hasher.finalize());
    cmd_tx.send(TransportCommand::SendControl(json!({
        "type": "file_complete",
        "transfer_id": transfer_id,
        "total_size": offset,
        "sha256_hex": sha256_hex,
        "ok": true,
    })))?;
    wait("file_complete", offset)?;
    update_transfer(
        state,
        TransferProgress {
            transfer_id: transfer_id.into(),
            file_name,
            direction: "upload".into(),
            total_size,
            done_size: offset,
            completed: true,
            ok: true,
            error: None,
        },
    );
    Ok(())
}

struct GroupHubHandle {
    cmd_tx: mpsc::Sender<HubCommand>,
    secret: GroupSecret,
    local_id: String,
    peer_id: String,
    session_label: String,
    task: tokio::task::JoinHandle<()>,
}

impl GroupHubHandle {
    async fn send_signal(&mut self, signal: &V5Signal) -> Result<()> {
        let ctx = EnvelopeContext::Signal {
            sender: &self.local_id,
            recipient: &self.peer_id,
            session: &self.session_label,
        };
        let ciphertext = self.secret.seal(&ctx, signal)?;
        self.cmd_tx
            .send(HubCommand::RtcSignal {
                target_device_id: self.peer_id.clone(),
                session_id: self.session_label.clone(),
                ciphertext,
            })
            .await?;
        Ok(())
    }
}

impl Drop for GroupHubHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum ActiveRoute {
    Migrating(MigratingRoute),
    Lan {
        socket: tokio::net::UdpSocket,
        remote: SocketAddr,
        buf: Vec<u8>,
    },
}

impl ActiveRoute {
    #[allow(dead_code)]
    fn current_route(&self) -> Route {
        match self {
            Self::Migrating(m) => m.current_route(),
            Self::Lan { .. } => Route::Lan,
        }
    }

    async fn send(&self, pkt: Vec<u8>) -> Result<()> {
        match self {
            Self::Migrating(m) => m.send(pkt).await,
            Self::Lan { socket, remote, .. } => {
                socket.send_to(&pkt, *remote).await?;
                Ok(())
            }
        }
    }

    async fn recv_session(&mut self, session: &mut Session) -> Result<TransportEvent> {
        match self {
            Self::Migrating(m) => m.recv_session(session).await,
            Self::Lan { socket, remote, buf } => {
                loop {
                    let (n, src) = socket.recv_from(buf).await?;
                    if src != *remote {
                        continue;
                    }
                    let Ok(ev) = session.ingest(&buf[..n], Instant::now()) else {
                        continue;
                    };
                    return Ok(TransportEvent::Session(ev));
                }
            }
        }
    }

    fn switch_and_release(&mut self, direct: DirectPath, session: &mut Session) {
        if let Self::Migrating(m) = self {
            m.switch(direct);
            let _ = m.release_drained_relay();
            session.set_route(m.current_route());
        }
    }
}

struct EstablishedController {
    session: Session,
    route: ActiveRoute,
    session_id: [u8; 16],
    upgrade_rx: Option<watch::Receiver<Option<DirectPath>>>,
    upgrade_job: Option<tokio::task::JoinHandle<()>>,
    hub: Option<GroupHubHandle>,
}

async fn establish_v5_session(target: &ConnectTarget) -> Result<EstablishedController> {
    let negotiated_profile = |mut profile: StreamProfile| -> StreamProfile {
        if profile.true_color_444 {
            let ok_444 = create_video_d3d11_device()
                .ok()
                .and_then(|b| {
                    let codec = if profile.codec.eq_ignore_ascii_case("h264") {
                        lumadesk_proto::media::VideoCodecId::H264
                    } else {
                        lumadesk_proto::media::VideoCodecId::Hevc
                    };
                    crate::nvdec::NvdecDecoder::probe_capabilities(&b.device, codec, true, false).ok()
                })
                .unwrap_or(false);
            if !ok_444 {
                tracing::info!("Controller GPU lacks NVDEC 4:4:4 capability; negotiating 4:2:0 MF D3D11 fallback");
                profile.true_color_444 = false;
            }
        }
        profile
    };

    match target {
        ConnectTarget::Assist {
            device_code,
            pin,
            worker_url,
            signaling_mode,
            custom_signaling_url,
            require_direct: _,
            headless,
            turn,
            identity,
            profile,
        } => {
            let mut p = negotiated_profile(profile.clone());
            if *headless {
                p.mode = StreamMode::Headless;
            }
            let signaling = select_assist_signaling(signaling_mode, custom_signaling_url, worker_url);
            let turn_race = build_turn_race(turn.as_ref());
            let cfg = AssistConnectConfig {
                device_code: device_code.clone(),
                pin: Zeroizing::new(pin.clone()),
                controller_id: format!("ctrl-{}", &identity.fingerprint()[..8]),
                identity: identity.clone(),
                signaling,
                stream_profile: p,
                local_turn: turn_race.custom,
                cloudflare_turn: turn_race.cloudflare,
                stun_servers: None,
                stun_timeout: Duration::from_millis(600),
                offer_timeout: Duration::from_secs(15),
                upnp_candidates: Vec::new(),
                network_inventory: None,
            };
            let conn = connect_assist(cfg).await?;
            Ok(EstablishedController {
                session: conn.session,
                route: ActiveRoute::Migrating(conn.route),
                session_id: [0u8; 16],
                upgrade_rx: Some(conn.upgrade_rx),
                upgrade_job: None,
                hub: None,
            })
        }
        ConnectTarget::ManualDirect {
            endpoint,
            device_code,
            pin,
            expected_pubkey,
            group_secret_code,
            local_device_id,
            headless,
            identity,
            profile,
            ..
        } => {
            let addrs = resolve_manual(endpoint).await?;
            let remote = *addrs
                .first()
                .ok_or_else(|| anyhow!("无法解析目标地址: {endpoint}"))?;
            let mut p = negotiated_profile(profile.clone());
            if *headless {
                p.mode = StreamMode::Headless;
            }
            let bind_addr = if remote.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
            let socket = tokio::net::UdpSocket::bind(bind_addr).await?;
            let pending = PendingOffer::new(
                identity,
                local_device_id.clone(),
                NatProfile {
                    mapping: Mapping::Cone,
                    port_stride: None,
                },
                Default::default(),
                p,
            )?;
            let sid = pending.offer().session_id;
            let secret_holder;
            let pinned_peer = expected_pubkey.ok_or_else(|| {
                anyhow!("手动直连需要先确认目标设备指纹或从局域网列表选择")
            })?;
            let auth = if let Some(code) = group_secret_code.as_deref() {
                secret_holder = GroupSecret::from_code(code)?;
                ControllerAuth::Group(&secret_holder)
            } else {
                let mut ctx = b"strata-v5-assistance-".to_vec();
                ctx.extend(device_code.as_bytes());
                let tag = lumadesk_proto::crypto::hmac_sha256(&pinned_peer, &ctx);
                let salt: [u8; 16] = tag[..16].try_into().unwrap();
                ControllerAuth::Pin { digits: pin, salt }
            };
            let peer = OfflinePeer {
                local_id: local_device_id,
                peer_id: device_code,
                pinned_peer,
            };
            let est = connect_offline(
                &socket,
                remote,
                &peer,
                pending,
                auth,
                (Instant::now() + Duration::from_secs(10)).into(),
            )
            .await?;
            Ok(EstablishedController {
                session: est.session,
                route: ActiveRoute::Lan {
                    socket,
                    remote: est.remote_addr,
                    buf: vec![0u8; 4096],
                },
                session_id: sid,
                upgrade_rx: None,
                upgrade_job: None,
                hub: None,
            })
        }
        ConnectTarget::GroupDevice {
            secret_code,
            worker_url,
            local_device_id,
            peer_device_id,
            peer_pubkey,
            lan_addr,
            headless,
            allow_relay,
            turn,
            identity,
            profile,
            ..
        } => {
            let secret = GroupSecret::from_code(secret_code)?;
            let mut p = negotiated_profile(profile.clone());
            if *headless {
                p.mode = StreamMode::Headless;
            }

            // Mode 1/2 fast path: try direct offline LAN socket first when mDNS saw the peer locally
            if let Some(remote) = *lan_addr {
                let bind_addr = if remote.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
                if let Ok(socket) = tokio::net::UdpSocket::bind(bind_addr).await {
                    if let Ok(pending) = PendingOffer::new(
                        identity,
                        local_device_id.clone(),
                        NatProfile {
                            mapping: Mapping::Cone,
                            port_stride: None,
                        },
                        Default::default(),
                        p.clone(),
                    ) {
                        let sid = pending.offer().session_id;
                        let peer = OfflinePeer {
                            local_id: local_device_id,
                            peer_id: peer_device_id,
                            pinned_peer: *peer_pubkey,
                        };
                        let auth = ControllerAuth::Group(&secret);
                        if let Ok(est) = connect_offline(
                            &socket,
                            remote,
                            &peer,
                            pending,
                            auth,
                            (Instant::now() + Duration::from_millis(850)).into(),
                        )
                        .await
                        {
                            return Ok(EstablishedController {
                                session: est.session,
                                route: ActiveRoute::Lan {
                                    socket,
                                    remote: est.remote_addr,
                                    buf: vec![0u8; 4096],
                                },
                                session_id: sid,
                                upgrade_rx: None,
                                upgrade_job: None,
                                hub: None,
                            });
                        }
                    }
                }
            }

            // Mode 3/4 WAN Device Group via GroupHubClient + NAT hole punching + 900ms TURN race
            let sanitized_worker = sanitize_worker_url(worker_url);
            let hub = GroupHubClient::new(&sanitized_worker, &secret.room_id(), local_device_id, HubRole::Client)?;
            let (cmd_tx, cmd_rx) = mpsc::channel(64);
            let (ev_tx, mut ev_rx) = mpsc::channel(64);
            let task = tokio::spawn(async move {
                let _ = hub.run(cmd_rx, ev_tx).await;
            });

            let udp = Arc::new(DualUdp::bind(0)?);
            let candidates = udp.inventory().candidates(udp.local_port()?);
            let measurement = probe_default_nat(&udp, Duration::from_millis(400)).await;
            let local_nat = measurement.profile.unwrap_or(NatProfile {
                mapping: Mapping::Symmetric,
                port_stride: None,
            });

            let pending = PendingOffer::new(
                identity,
                local_device_id.clone(),
                local_nat,
                candidates,
                p,
            )?;
            let offer = pending.offer().clone();
            let sid = offer.session_id;
            let punch_token = offer.punch_token;
            let s_label: String = sid.iter().map(|b| format!("{b:02x}")).collect();

            let mut hub_handle = GroupHubHandle {
                cmd_tx,
                secret: GroupSecret::from_code(secret_code)?,
                local_id: local_device_id.clone(),
                peer_id: peer_device_id.clone(),
                session_label: s_label.clone(),
                task,
            };
            let offer_signal = V5Signal::SessionOffer(offer);
            hub_handle.send_signal(&offer_signal).await?;

            // Wait for SessionAnswer with idempotent offer resends at 2.5s and 5.5s
            let started_wait = tokio::time::Instant::now();
            let resend_at = [
                started_wait + Duration::from_millis(2500),
                started_wait + Duration::from_millis(5500),
            ];
            let deadline = started_wait + Duration::from_secs(12);
            let mut next_resend = 0usize;
            let answer = loop {
                let step_deadline = if next_resend < resend_at.len() {
                    resend_at[next_resend].min(deadline)
                } else {
                    deadline
                };
                let ev_opt = match tokio::time::timeout_at(step_deadline, ev_rx.recv()).await {
                    Ok(Some(ev)) => Some(ev),
                    Ok(None) => anyhow::bail!("设备空间信令连接已断开"),
                    Err(_) => None,
                };
                let Some(ev) = ev_opt else {
                    if next_resend < resend_at.len() && tokio::time::Instant::now() < deadline {
                        next_resend += 1;
                        let _ = hub_handle.send_signal(&offer_signal).await;
                        continue;
                    }
                    anyhow::bail!("等待设备响应超时");
                };
                if let HubEvent::RtcSignal {
                    device_id,
                    session_id,
                    ciphertext,
                    ..
                } = ev
                {
                    if device_id == *peer_device_id && session_id == s_label {
                        let ctx = EnvelopeContext::Signal {
                            sender: peer_device_id,
                            recipient: local_device_id,
                            session: &s_label,
                        };
                        if let Ok(sig) = secret.open(&ctx, &ciphertext) {
                            match sig {
                                V5Signal::SessionAnswer(ans) => break ans,
                                V5Signal::SessionClose(close) => anyhow::bail!(close.reason),
                                _ => {}
                            }
                        }
                    }
                }
            };

            let negotiated = answer.negotiated_profile.clone();
            let keys = pending.finish(&answer, peer_pubkey)?;
            let auth = keys.punch_authenticator(punch_token);
            let mut race = build_turn_race(turn.as_ref());
            if let Some(node) = answer.turn_servers.first() {
                if race.custom.is_none() {
                    race.custom = Some(node.clone());
                }
            }

            let coordinator = Arc::new(PunchCoordinator {
                udp,
                auth,
                controller: true,
                local_mapping: local_nat.mapping,
                peer_mapping: answer.nat_profile.mapping,
            });
            let has_turn = race.custom.is_some() || race.cloudflare.is_some();
            let started = tokio::time::Instant::now();
            let choice = if *allow_relay && has_turn {
                let direct = coordinator.run(&answer.candidates);
                let relay = race.activate(started);
                tokio::pin!(direct, relay);
                tokio::select! {
                    biased;
                    Some(path) = &mut direct => ConnectionPath::Direct(path),
                    relay = &mut relay => ConnectionPath::Relay(relay?),
                }
            } else {
                let direct = tokio::time::timeout(
                    Duration::from_secs(8),
                    coordinator.run_with_window(&answer.candidates, LONG_PUNCH_WINDOW),
                )
                .await
                .context("P2P 打洞超时")?
                .ok_or_else(|| anyhow!("P2P 直连未通（且未启用中继回落）"))?;
                ConnectionPath::Direct(direct)
            };

            let mut session = Session::new(
                sid,
                negotiated.mode,
                Route::Wan,
                SessionRole::Controller,
                keys,
            );
            let mut upgrade_rx = None;
            let mut upgrade_job = None;

            let route = match choice {
                ConnectionPath::Direct(path) => {
                    let route = MigratingRoute::direct(path);
                    session.set_route(route.current_route());
                    route
                }
                ConnectionPath::Relay(allocation) => {
                    let SocketAddr::V4(relayed) = allocation.relayed_addr else {
                        anyhow::bail!("TURN 中继需要 IPv4 地址");
                    };
                    let _ = hub_handle
                        .send_signal(&V5Signal::PunchUpdate(PunchUpdate {
                            session_id: sid,
                            candidates: Candidates {
                                relay_v4: vec![relayed],
                                ..Candidates::default()
                            },
                        }))
                        .await;
                    let peer_relay = if let Some(relay) = answer.candidates.relay_v4.first() {
                        *relay
                    } else {
                        tokio::time::timeout(Duration::from_secs(5), async {
                            while let Some(event) = ev_rx.recv().await {
                                let HubEvent::RtcSignal { device_id, session_id, ciphertext, .. } = event else {
                                    continue;
                                };
                                if device_id != *peer_device_id || session_id != s_label {
                                    continue;
                                }
                                let ctx = EnvelopeContext::Signal {
                                    sender: peer_device_id,
                                    recipient: local_device_id,
                                    session: &s_label,
                                };
                                match secret.open::<V5Signal>(&ctx, &ciphertext) {
                                    Ok(V5Signal::PunchUpdate(update)) if update.session_id == sid => {
                                        if let Some(relay) = update.candidates.relay_v4.first() {
                                            return Ok(*relay);
                                        }
                                    }
                                    Ok(V5Signal::SessionClose(close)) => anyhow::bail!(close.reason),
                                    _ => {}
                                }
                            }
                            anyhow::bail!("设备空间信令连接已断开")
                        }).await.context("等待对端 TURN 中继候选超时")??
                    };
                    let route = MigratingRoute::new(allocation.attach(peer_relay.into()).await?);
                    session.set_route(Route::Relay);
                    let (utx, urx) = watch::channel(None);
                    let coord = coordinator.clone();
                    let remote_cands = answer.candidates.clone();
                    upgrade_job = Some(tokio::spawn(async move {
                        let _ = HotUpgradeController::new(
                            tokio::time::Instant::now(),
                            Duration::from_millis(6),
                        )
                        .run_coordinated(&coord, &remote_cands, Duration::from_millis(800), utx)
                        .await;
                    }));
                    upgrade_rx = Some(urx);
                    route
                }
            };

            Ok(EstablishedController {
                session,
                route: ActiveRoute::Migrating(route),
                session_id: sid,
                upgrade_rx,
                upgrade_job,
                hub: Some(hub_handle),
            })
        }
    }
}

fn build_turn_race(cfg: Option<&TurnConfig>) -> TurnTransportRace {
    TurnTransportRace {
        custom: cfg.and_then(|c| c.custom.as_ref().and_then(|n| n.to_node())),
        cloudflare: cfg.and_then(|c| c.cloudflare.as_ref().and_then(|n| n.to_node())),
        transaction_timeout: Duration::from_secs(3),
    }
}

fn select_assist_signaling(
    signaling_mode: &str,
    custom_signaling_url: &str,
    worker_url: &str,
) -> AssistSignaling {
    let custom = sanitize_worker_url(custom_signaling_url);
    let fallback = sanitize_worker_url(worker_url);
    if signaling_mode == "cloudflare_custom" && !custom.is_empty() {
        AssistSignaling::Worker(custom)
    } else if signaling_mode == "cloudflare_custom" && !fallback.is_empty() {
        AssistSignaling::Worker(fallback)
    } else {
        AssistSignaling::Emqx(DEFAULT_EMQX_WSS_URL.to_string())
    }
}

fn route_label(route: &ActiveRoute) -> String {
    match route {
        ActiveRoute::Lan { remote, .. } => {
            if is_usb_socket_addr(*remote) {
                "USB 直连".to_string()
            } else {
                "LAN 直连".to_string()
            }
        }
        ActiveRoute::Migrating(m) => {
            if let Some(dp) = m.direct_path() {
                match classify_direct_path_kind(dp.kind, dp.remote_addr) {
                    "usb" => "USB 直连",
                    "lan" => "LAN 直连",
                    "mesh" => "虚拟网直连",
                    "ipv6_direct" => "IPv6 直连",
                    _ => "P2P 直连",
                }
                .to_string()
            } else {
                "TURN 中继".to_string()
            }
        }
    }
}

fn apply_session_exit_state(
    st: &mut PlayerLiveState,
    res: Result<String>,
    cancelled: bool,
) -> String {
    st.connected = false;
    st.connecting = false;
    match res {
        Ok(r) => {
            st.phase = "disconnected".into();
            st.detail.clear();
            st.message = r.clone();
            r
        }
        Err(e) => {
            let err_text = e.to_string();
            let reason = format!("连接已结束：{e:#}");
            st.phase = if cancelled { "disconnected" } else { "failed" }.into();
            st.detail = err_text;
            st.message = reason.clone();
            reason
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_exit_preserves_failed_phase_and_detail_on_error() {
        let mut st = PlayerLiveState {
            connected: false,
            connecting: true,
            phase: "connecting".into(),
            message: "正在连接...".into(),
            ..Default::default()
        };
        let reason = apply_session_exit_state(&mut st, Err(anyhow!("P2P 打洞超时")), false);
        assert!(!st.connected);
        assert!(!st.connecting);
        assert_eq!(st.phase, "failed");
        assert_eq!(st.detail, "P2P 打洞超时");
        assert!(st.message.contains("P2P 打洞超时"));
        assert_eq!(reason, st.message);

        let mut st_ok = PlayerLiveState {
            connected: true,
            connecting: false,
            phase: "streaming".into(),
            detail: "stale".into(),
            ..Default::default()
        };
        let ok_reason = apply_session_exit_state(&mut st_ok, Ok("已主动断开".into()), true);
        assert!(!st_ok.connected);
        assert_eq!(st_ok.phase, "disconnected");
        assert!(st_ok.detail.is_empty());
        assert_eq!(ok_reason, "已主动断开");
    }

    #[test]
    fn win_player_assist_defaults_to_emqx_and_strips_legacy_fake_domain() {
        assert!(matches!(
            select_assist_signaling(
                "emqx_cn_e2ee",
                "",
                "https://signal.lumadesk.workers.dev"
            ),
            AssistSignaling::Emqx(url) if url == "wss://broker-cn.emqx.io:8084/mqtt"
        ));
        assert!(matches!(
            select_assist_signaling(
                "cloudflare_custom",
                "https://signal.lumadesk.workers.dev",
                "https://signal.strata-remote.workers.dev"
            ),
            AssistSignaling::Emqx(url) if url == "wss://broker-cn.emqx.io:8084/mqtt"
        ));
        assert!(matches!(
            select_assist_signaling(
                "cloudflare_custom",
                "https://my-cf.workers.dev",
                ""
            ),
            AssistSignaling::Worker(url) if url == "https://my-cf.workers.dev"
        ));
    }

    #[test]
    fn scene_presets_reset_to_native_resolution_when_leaving_5g_saver() {
        for preset in ["balanced", "office_444", "game_120hz"] {
            let p = scene_preset_quality_payload(preset);
            assert_eq!(p["width"], 0, "{preset} must send width=0 for native resolution");
            assert_eq!(p["height"], 0, "{preset} must send height=0 for native resolution");
        }
        let saver = scene_preset_quality_payload("5g_saver");
        assert_eq!(saver["width"], 1280);
        assert_eq!(saver["height"], 720);
    }
}

fn scene_preset_quality_payload(preset: &str) -> Value {
    match preset {
        "office_444" => json!({
            "type": "quality", "codec": "hevc", "fps": 60,
            "bitrate_kbps": 18000, "width": 0, "height": 0,
            "yuv444": true, "hdr10": false, "full_range": true
        }),
        "game_120hz" => json!({
            "type": "quality", "codec": "hevc", "fps": 120,
            "bitrate_kbps": 35000, "width": 0, "height": 0,
            "yuv444": false, "hdr10": false, "full_range": true
        }),
        "5g_saver" => json!({
            "type": "quality", "codec": "h264", "fps": 30,
            "bitrate_kbps": 4500, "width": 1280, "height": 720,
            "yuv444": false, "hdr10": false
        }),
        _ => json!({
            "type": "quality", "codec": "hevc", "fps": 60,
            "bitrate_kbps": 15000, "width": 0, "height": 0,
            "yuv444": false, "hdr10": false, "full_range": true
        }),
    }
}
