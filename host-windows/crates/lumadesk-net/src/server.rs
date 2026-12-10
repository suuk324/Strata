use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use lumadesk_audio::mic_render::{
    probe_virtual_mic_status_with_fallback, MicRenderer,
};
use lumadesk_audio::opus_enc::LowLatencyOpusEncoder;
use lumadesk_audio::{AudioCapturer, TARGET_CHANNELS, TARGET_SAMPLE_RATE};
use lumadesk_capture::{
    capture_desktop_thumbnail_jpeg, detect_best_gpu_name, enumerate_displays, CaptureResult,
    ScreenCapturer,
};
use lumadesk_encode::{bgra_to_nv12_cpu, EncoderConfig, VideoEncoder};
use lumadesk_input::gamepad::{VirtualGamepadBridge, XUsbReport};
use lumadesk_input::{
    clipboard_sequence_number, get_clipboard_image_png, get_clipboard_text, lock_workstation,
    set_clipboard_image_png, set_clipboard_text, switch_foreground_ime_english, InputInjector,
    MAX_CLIPBOARD_IMAGE_BYTES,
};
use lumadesk_proto::arq::{
    ArqPacket, ArqStreamEngine, STREAM_CONTROL, STREAM_FILE, STREAM_TERMINAL,
};
use lumadesk_proto::audio_codec::encode_stereo_packet;
use lumadesk_proto::control::{
    decode_control_payload, encode_control_payload, AudioControlMsg, AuthRequest, AuthResponse,
    ClientHello, ClipboardSync, ControlMsgType, CursorShapeMsg, FileChunkMsg, FileCompleteMsg,
    FileDownloadReq, FileListReq, FileUploadInit, HostCapabilities, HostStateSync, ImageClipboardSync, PingPong,
    MicReceiverState, MicUplinkStatus, MicUplinkStop, PowerActionMsg, PrivacyModeMsg,
    ServerHello, StartStreamRequest, StatsReport,
    StreamStartedResponse, TerminalDataMsg, TerminalOpenMsg, TerminalResizeMsg,
    TerminalStatusKind, TerminalStatusMsg, ThumbnailResponse,
    UpdateStreamConfig,
};
use lumadesk_proto::crypto::{
    random_bytes, EphemeralKeyPair, ReplayWindow, SessionCipher, DIRECTION_C2S, DIRECTION_S2C,
};
use lumadesk_proto::media::{
    build_plain_udp_packet, decode_input_batch, open_udp_packet, packetize_video_frame,
    seal_udp_packet, AudioCodecId, AudioPacket, CursorPosPacket, InputEvent, NackBitmapPacket,
    UdpChannel, UdpEnvelopeHeader, VideoCodecId, VideoShard, SESSION_CLOSE_AUDIO_RESTORE_FAILED, SESSION_CLOSE_CONFIRMED,
    SESSION_CLOSE_REQUEST, UDP_HEADER_LEN, VIDEO_FLAG_FULL_RANGE,
    VIDEO_FLAG_HDR10, VIDEO_FLAG_YUV444,
};
use lumadesk_proto::ratelimit::AuthRateLimiter;
use lumadesk_proto::{MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};
use rand::Rng;
use tokio::sync::{mpsc, watch, Notify, Semaphore};
use tracing::{debug, error, info, warn};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

use crate::discovery::{
    collect_host_ip_inventory, spawn_bonjour_hot_reloader, spawn_lan_discovery,
};
use crate::file_transfer::{file_failure, list_directory, ActiveDownload, FileTransferManager};
use crate::pacer::{compress_raw_deflate, GccRateController, HighResFrameTimer, MediaTransport};
use crate::privacy::{apply_privacy_mode, disable_privacy_curtain};
use crate::signaling::spawn_emqx_signaling_daemon;
use crate::state::{HostSettings, HostStateStore, SessionTransport};
use crate::stun::{
    classify_nat, is_stun_packet, parse_stun_binding_response, send_stun_probes_on_socket,
    DualUdpSocket,
};
use crate::terminal::{TerminalCommand, TerminalEvent, TerminalWorker};
use crate::turn::{
    canonical_socket_addr, is_turn_control_or_indication, parse_channel_data, parse_turn_message,
    send_normalized, spawn_turn_relay_daemon, try_send_normalized, TurnMessage, TurnRelayManager,
};

/// Independent monotonic sequence counters per outbound UDP channel so every channel
/// enjoys the full 256-packet RFC 6479 anti-replay reordering budget independently.
struct ChannelSeqCounters {
    reliable_control: AtomicU64,
    video: AtomicU64,
    audio: AtomicU64,
    cursor: AtomicU64,
    pong: AtomicU64,
    haptics: AtomicU64,
    other: AtomicU64,
}

impl ChannelSeqCounters {
    fn new() -> Self {
        Self {
            reliable_control: AtomicU64::new(1),
            video: AtomicU64::new(1),
            audio: AtomicU64::new(1),
            cursor: AtomicU64::new(1),
            pong: AtomicU64::new(1),
            haptics: AtomicU64::new(1),
            other: AtomicU64::new(1),
        }
    }

    fn next(&self, ch: UdpChannel) -> u64 {
        let ctr = match ch {
            UdpChannel::ReliableControl => &self.reliable_control,
            UdpChannel::Video => &self.video,
            UdpChannel::Audio => &self.audio,
            UdpChannel::CursorPos => &self.cursor,
            UdpChannel::UdpPong => &self.pong,
            UdpChannel::GamepadHaptics => &self.haptics,
            _ => &self.other,
        };
        ctr.fetch_add(1, Ordering::Relaxed)
    }
}

/// Recent encoded video shards ring buffer (12 frames) + 64-frame timestamp ring
/// for LAN NACK selective retransmission and exact NVENC RFI timestamp invalidation.
struct RecentShardsCache {
    frames: VecDeque<(u32, u64, Vec<VideoShard>)>,
    evicted_ts: VecDeque<(u32, u64)>,
}

impl RecentShardsCache {
    fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(16),
            evicted_ts: VecDeque::with_capacity(64),
        }
    }

    fn insert(&mut self, frame_id: u32, timestamp_us: u64, shards: Vec<VideoShard>) {
        if let Some((ev_fid, ev_ts, _)) = (self.frames.len() >= 12)
            .then(|| self.frames.pop_front())
            .flatten()
        {
            if self.evicted_ts.len() >= 64 {
                self.evicted_ts.pop_front();
            }
            self.evicted_ts.push_back((ev_fid, ev_ts));
        }
        self.frames.push_back((frame_id, timestamp_us, shards));
    }

    fn find_missing(&self, nack: &NackBitmapPacket) -> Vec<VideoShard> {
        let Some((_, _, shards)) = self.frames.iter().find(|(fid, _, _)| *fid == nack.frame_id)
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for bit in 0..64u16 {
            if (nack.missing_mask & (1u64 << bit)) != 0 {
                let target_idx = nack.base_shard.saturating_add(bit);
                if let Some(s) = shards.iter().find(|sh| sh.shard_index == target_idx) {
                    out.push(s.clone());
                }
            }
        }
        out
    }

    fn evicted_timestamp_for(&self, frame_id: u32) -> Option<u64> {
        self.evicted_ts
            .iter()
            .find(|(fid, _)| *fid == frame_id)
            .map(|(_, ts)| *ts)
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.evicted_ts.clear();
    }
}

#[derive(Default)]
enum FrameRecovery {
    #[default]
    None,
    Invalidate(u64),
    Keyframe,
}

impl FrameRecovery {
    fn record(&mut self, timestamp: u64) {
        match *self {
            Self::None => *self = Self::Invalidate(timestamp),
            Self::Invalidate(previous) if previous == timestamp => {}
            _ => *self = Self::Keyframe,
        }
    }
}

struct PendingSession {
    via_turn: bool,
    supports_host_state_sync: bool,
    session_id: u32,
    client_id: String,
    client_name: String,
    platform: String,
    client_eph_b64: String,
    cached_server_hello_pkt: Vec<u8>,
    peer: SocketAddr,
    cipher: SessionCipher,
    tx_seq: ChannelSeqCounters,
    replay_windows: HashMap<u8, ReplayWindow>,
    arq_control: ArqStreamEngine,
    created_at: Instant,
}

pub enum OutboundClipboard {
    Text(String),
    ImagePng(Vec<u8>),
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

pub fn spawn_clipboard_watcher(
    stop: Arc<AtomicBool>,
    store: HostStateStore,
    last_remote_clip: Arc<Mutex<String>>,
    last_remote_img_hash: Arc<Mutex<[u8; 32]>>,
    on_change: impl Fn(OutboundClipboard) + Send + 'static,
) {
    tokio::spawn(async move {
        let mut last_seq = clipboard_sequence_number();
        let mut last_local_text = if store.state().settings.allow_clipboard {
            get_clipboard_text()
        } else {
            None
        };
        let mut last_local_img_hash: Option<[u8; 32]> =
            if store.state().settings.allow_clipboard {
                get_clipboard_image_png(MAX_CLIPBOARD_IMAGE_BYTES).map(|b| sha256_bytes(&b))
            } else {
                None
            };
        while !stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(450)).await;
            if !store.state().settings.allow_clipboard {
                last_local_text = None;
                last_local_img_hash = None;
                last_seq = clipboard_sequence_number();
                continue;
            }
            let seq = clipboard_sequence_number();
            if seq == last_seq {
                continue;
            }
            last_seq = seq;

            let cur_img = get_clipboard_image_png(MAX_CLIPBOARD_IMAGE_BYTES);
            let cur_text = get_clipboard_text();

            let img_sent = if let Some(png) = cur_img {
                let h = sha256_bytes(&png);
                let is_echo = *last_remote_img_hash.lock().unwrap() == h;
                let changed = last_local_img_hash != Some(h) || cur_text.as_deref().unwrap_or("").is_empty();
                last_local_img_hash = Some(h);
                if !is_echo && changed {
                    on_change(OutboundClipboard::ImagePng(png));
                    true
                } else {
                    false
                }
            } else {
                last_local_img_hash = None;
                false
            };

            if !img_sent {
                if let Some(cur) = cur_text {
                    let is_echo = *last_remote_clip.lock().unwrap() == cur;
                    if !cur.is_empty() && !is_echo {
                        last_remote_clip.lock().unwrap().clear();
                        on_change(OutboundClipboard::Text(cur.clone()));
                    }
                    last_local_text = Some(cur);
                } else {
                    last_local_text = None;
                }
            }
            let _ = &last_local_text;
        }
    });
}

#[derive(Clone, Copy)]
struct SessionRoute {
    peer: SocketAddr,
    via_turn: bool,
}

struct DirectUpgrade {
    expires_at: Instant,
    candidates: VecDeque<(SocketAddr, [u8; 8])>,
    committed: Option<(SocketAddr, [u8; 8])>,
}

const DIRECT_PROBE_MAGIC: &[u8; 4] = b"LDUP";

impl DirectUpgrade {
    fn response(&mut self, via_turn: bool, peer: SocketAddr, phase: u8, token: [u8; 8]) -> Option<bool> {
        if !via_turn {
            return (phase == 1 && self.committed == Some((peer, token))).then_some(false);
        }
        if Instant::now() >= self.expires_at {
            return None;
        }
        match phase {
            0 => {
                if !self.candidates.contains(&(peer, token)) {
                    if self.candidates.len() >= 32 {
                        self.candidates.pop_front();
                    }
                    self.candidates.push_back((peer, token));
                }
                Some(false)
            }
            1 if self.candidates.contains(&(peer, token)) => {
                self.committed = Some((peer, token));
                self.candidates.clear();
                Some(true)
            }
            _ => None,
        }
    }
}

struct ActiveSession {
    supports_host_state_sync: bool,
    session_id: u32,
    client_id: String,
    client_name: String,
    cipher: SessionCipher,
    route: Mutex<SessionRoute>,
    direct_upgrade: Mutex<DirectUpgrade>,
    peer_relay_uses_stream: bool,
    tx_seq: ChannelSeqCounters,
    replay_windows: Mutex<HashMap<u8, ReplayWindow>>,
    arq_control: Mutex<ArqStreamEngine>,
    arq_file: Mutex<ArqStreamEngine>,
    arq_terminal: Mutex<ArqStreamEngine>,
    keyframe_requested: AtomicBool,
    recovery: Mutex<FrameRecovery>,
    next_video_frame_id: AtomicU32,
    next_audio_frame_id: AtomicU32,
    last_stream_req: Mutex<Option<StartStreamRequest>>,
    network_feedback: Mutex<Option<NetworkFeedback>>,
    cursor_seq: AtomicU32,
    last_rx_unix_ms: AtomicU64,
    microphone: Mutex<MicUplinkController>,
    input_idle_released: AtomicBool,
    input_tx: mpsc::Sender<InputTaskCmd>,
    input_worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    recent_shards: Mutex<RecentShardsCache>,
    active_display_rect: Arc<Mutex<lumadesk_capture::RECT>>,
    stream_worker: Mutex<Option<StreamPipelineHandle>>,
    stream_gen: AtomicU64,
    stream_op_lock: Arc<tokio::sync::Mutex<()>>,
    thumbnail_cache: Mutex<Option<(Instant, ThumbnailResponse)>>,
    thumbnail_inflight: AtomicBool,
    file_manager: Mutex<FileTransferManager>,
    file_download: Mutex<Option<ActiveDownload>>,
    terminals: Mutex<HashMap<u32, TerminalWorker>>,
    closing_terminals: Mutex<Vec<watch::Receiver<()>>>,
    clip_stop: Arc<AtomicBool>,
    last_remote_clip: Arc<Mutex<String>>,
    last_remote_img_hash: Arc<Mutex<[u8; 32]>>,
}

impl ActiveSession {
    fn route(&self) -> SessionRoute {
        *self.route.lock().unwrap()
    }
}

pub enum MicUplinkReport {
    Status(MicUplinkStatus),
    LegacyNotice { code: String, message: String },
}

#[derive(Default)]
pub struct MicUplinkController {
    generation: u32,
    stopped: bool,
    reported: Option<MicReceiverState>,
    last_legacy_notice: Option<Instant>,
    pub renderer: Option<MicRenderer>,
}

impl MicUplinkController {
    pub fn accept_generation(&mut self, generation: u32) -> bool {
        if generation < self.generation {
            return false;
        }
        if generation != self.generation {
            self.renderer.take();
            self.generation = generation;
            self.stopped = false;
            self.reported = None;
        }
        !self.stopped
    }

    pub fn stop_generation(&mut self, generation: u32) {
        if generation >= self.generation {
            self.renderer.take();
            self.generation = generation;
            self.stopped = true;
        }
    }

    pub fn disable_if_active(&mut self) -> Option<MicUplinkReport> {
        if self.renderer.take().is_some() {
            self.stopped = self.generation != 0;
            return self.build_report(
                MicReceiverState::Disabled,
                Some("电脑端已关闭麦克风穿透".into()),
            );
        }
        None
    }

    pub fn build_report(&mut self, state: MicReceiverState, message: Option<String>) -> Option<MicUplinkReport> {
        if self.generation != 0 {
            if self.reported == Some(state) {
                return None;
            }
            self.reported = Some(state);
            Some(MicUplinkReport::Status(MicUplinkStatus {
                generation: self.generation,
                state,
                message,
            }))
        } else {
            let message = message?;
            if self.last_legacy_notice.is_some_and(|last| last.elapsed() < Duration::from_secs(10)) {
                return None;
            }
            self.last_legacy_notice = Some(Instant::now());
            let code = match state {
                MicReceiverState::Disabled => "ERR_MIC_DISABLED",
                MicReceiverState::NoDevice => "ERR_MIC_NO_DRIVER",
                _ => "ERR_MIC_UNAVAILABLE",
            };
            Some(MicUplinkReport::LegacyNotice {
                code: code.to_string(),
                message,
            })
        }
    }

    pub fn process_packet(
        &mut self,
        settings: &crate::state::HostSettings,
        generation: u32,
        bytes: &[u8],
    ) -> Option<MicUplinkReport> {
        if bytes.len() > 1400 {
            return None;
        }
        let packet = AudioPacket::decode(bytes).ok()?;
        if !self.accept_generation(generation) {
            return None;
        }
        if !settings.mic_passthrough {
            self.renderer.take();
            self.stopped = generation != 0;
            return self.build_report(
                MicReceiverState::Disabled,
                Some("电脑端未开启麦克风语音穿透".into()),
            );
        }
        if self.renderer.is_none() {
            let probe = probe_virtual_mic_status_with_fallback(
                Some(&settings.mic_target_device_id),
                settings.mic_direct_speaker_fallback,
            );
            let (Some(render_id), Some(render_name)) = (probe.render_device_id, probe.render_device_name) else {
                self.stopped = generation != 0;
                return self.build_report(
                    MicReceiverState::NoDevice,
                    Some("电脑端未检测到可用的虚拟麦克风设备".into()),
                );
            };
            match MicRenderer::start(
                render_id,
                render_name,
                probe.capture_device_id,
                settings.mic_auto_default && probe.using_virtual_cable,
            ) {
                Ok(renderer) => self.renderer = Some(renderer),
                Err(error) => {
                    warn!("Failed to start virtual mic renderer: {error:#}");
                    self.stopped = generation != 0;
                    return self.build_report(
                        MicReceiverState::Unavailable,
                        Some("电脑端虚拟麦克风启动失败".into()),
                    );
                }
            }
        }
        if self
            .renderer
            .as_ref()
            .is_some_and(|renderer| renderer.push_packet(&packet) && renderer.is_ready())
        {
            return self.build_report(MicReceiverState::Receiving, None);
        }
        None
    }

    pub fn poll_state(&mut self) -> Option<MicUplinkReport> {
        if self.renderer.as_ref().is_some_and(MicRenderer::has_exited) {
            self.renderer.take();
            self.stopped = self.generation != 0;
            return self.build_report(
                MicReceiverState::Unavailable,
                Some("电脑端虚拟麦克风已停止，请检查音频设备".into()),
            );
        } else if self
            .renderer
            .as_ref()
            .is_some_and(|renderer| renderer.idle_duration() > Duration::from_secs(3))
        {
            self.renderer.take();
            return self.build_report(MicReceiverState::Paused, None);
        }
        None
    }
}

fn send_mic_report(sess: &ActiveSession, report: MicUplinkReport) {
    let frame = match report {
        MicUplinkReport::Status(status) => encode_control_payload(ControlMsgType::MicUplinkStatus, &status),
        MicUplinkReport::LegacyNotice { code, message } => encode_control_payload(
            ControlMsgType::HostNotice,
            &lumadesk_proto::control::HostNoticeMsg { code, message },
        ),
    };
    if let Ok(frame) = frame {
        sess.arq_control.lock().unwrap().queue_message(&frame);
    }
}

// Retain only the information needed to answer a lost receipt. A completed
// session can never accept input or affect a replacement session.
struct ClosedSession {
    session_id: u32,
    peer: SocketAddr,
    via_turn: bool,
    cipher: SessionCipher,
    request_replay: ReplayWindow,
    next_reply_seq: u64,
    expires_at: Instant,
    cleanup: SessionCleanup,
}

struct SessionCleanup {
    closing_terminals: Vec<watch::Receiver<()>>,
    audio_restored: bool,
}

impl ClosedSession {
    async fn confirm(&mut self, udp_socket: &DualUdpSocket, turn_mgr: &TurnRelayManager) {
        if self.cleanup.closing_terminals.iter().any(|completion| completion.has_changed().is_ok()) {
            return;
        }
        let receipt = if self.cleanup.audio_restored {
            SESSION_CLOSE_CONFIRMED
        } else {
            SESSION_CLOSE_AUDIO_RESTORE_FAILED
        };
        let seq = self.next_reply_seq;
        self.next_reply_seq += 1;
        if let Ok(packet) = seal_udp_packet(
            &self.cipher,
            DIRECTION_S2C,
            self.session_id,
            UdpChannel::SessionClose,
            seq,
            &receipt,
        ) {
            send_udp_or_turn(udp_socket, turn_mgr, self.peer, self.via_turn, &packet).await;
        }
    }
}

#[derive(Clone, Copy)]
struct NetworkFeedback {
    received_at: Instant,
    loss_pct: f32,
    delay_gradient_ms: f32,
}

enum InputTaskCmd {
    Events { epoch: u64, events: Vec<InputEvent> },
    ForceReleases { events: Vec<InputEvent> },
    ReleaseAll,
}

pub struct WebRtcDatagram {
    pub source: SocketAddr,
    pub relay: Option<SocketAddr>,
    pub data: Vec<u8>,
}

pub struct HostServer {
    pub store: HostStateStore,
    pub gpu_name: String,
    pub bonjour_active: Arc<AtomicBool>,
    pub signaling_online: Arc<AtomicBool>,
    pub stun_public_addr: Arc<Mutex<Option<String>>>,
    pub upnp_public_addr: Arc<Mutex<Option<String>>>,
    pub verified_wan_info: Arc<Mutex<Option<(String, u64)>>>,
    pub nat_type: Arc<Mutex<String>>,
    pub stun_reply_count: Arc<AtomicU32>,
    stun_gen: Arc<AtomicU64>,
    stun_wake: Arc<Notify>,
    pub turn_mgr: TurnRelayManager,
    turn_shutdown: Mutex<Option<mpsc::Sender<std::sync::mpsc::Sender<bool>>>>,
    shutting_down: AtomicBool,
    session_command_tx: Mutex<Option<mpsc::Sender<SessionCommand>>>,
    host_state_changed: Notify,
    host_mute_failure: Mutex<Option<String>>,
    terminal_slots: Arc<Semaphore>,
    #[cfg(test)]
    input_release_observer: Mutex<Option<mpsc::UnboundedSender<()>>>,
    #[cfg(test)]
    paired_media_session: Mutex<Option<tokio::sync::oneshot::Sender<Arc<ActiveSession>>>>,
    #[cfg(test)]
    native_controller_fixture: Option<native_controller_loopback::SyntheticDesktop>,
    udp_socket_ref: Arc<Mutex<Option<Arc<DualUdpSocket>>>>,
    webrtc_packets: Mutex<Option<mpsc::Sender<WebRtcDatagram>>>,
    v5_lan_packets: Mutex<Option<mpsc::Sender<(SocketAddr, Vec<u8>)>>>,
    v5_lan_peer: Mutex<Option<SocketAddr>>,
}

struct DisconnectRequest {
    confirmation: Option<(Instant, std::sync::mpsc::Sender<()>)>,
}

enum SessionCommand {
    Disconnect(DisconnectRequest),
    Revoke {
        client_id: String,
        deadline: Instant,
        reply: std::sync::mpsc::Sender<Result<(), RevokeDeviceError>>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DisconnectError {
    Unavailable,
    TimedOut,
}

#[derive(Debug)]
pub enum RevokeDeviceError {
    Unavailable,
    TimedOut,
    SaveFailed(anyhow::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConnectivitySelfTestError {
    NetworkUnavailable,
    ProbeTimedOut,
}

impl HostServer {
    pub fn new(store: HostStateStore) -> Self {
        let gpu_name = detect_best_gpu_name();
        let turn_mgr = TurnRelayManager::new();
        turn_mgr.set_enabled(store.settings().turn_mode != "off");
        Self {
            store,
            gpu_name,
            bonjour_active: Arc::new(AtomicBool::new(false)),
            signaling_online: Arc::new(AtomicBool::new(false)),
            stun_public_addr: Arc::new(Mutex::new(None)),
            upnp_public_addr: Arc::new(Mutex::new(None)),
            verified_wan_info: Arc::new(Mutex::new(None)),
            nat_type: Arc::new(Mutex::new("检测中".to_string())),
            stun_reply_count: Arc::new(AtomicU32::new(0)),
            stun_gen: Arc::new(AtomicU64::new(0)),
            stun_wake: Arc::new(Notify::new()),
            turn_mgr,
            turn_shutdown: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            session_command_tx: Mutex::new(None),
            host_state_changed: Notify::new(),
            host_mute_failure: Mutex::new(None),
            terminal_slots: Arc::new(Semaphore::new(4)),
            #[cfg(test)]
            input_release_observer: Mutex::new(None),
            #[cfg(test)]
            paired_media_session: Mutex::new(None),
            #[cfg(test)]
            native_controller_fixture: None,
            udp_socket_ref: Arc::new(Mutex::new(None)),
            webrtc_packets: Mutex::new(None),
            v5_lan_packets: Mutex::new(None),
            v5_lan_peer: Mutex::new(None),
        }
    }

    pub fn try_acquire_terminal_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.terminal_slots.clone().try_acquire_owned().ok()
    }

    pub fn current_capabilities(&self) -> HostCapabilities {
        self.host_capabilities(&self.store.settings())
    }

    pub fn build_host_state_sync(&self) -> HostStateSync {
        build_host_state_sync_from_store(&self.store)
    }

    pub fn attach_v5_lan_transport(&self) -> mpsc::Receiver<(SocketAddr, Vec<u8>)> {
        let (tx, rx) = mpsc::channel(1024);
        *self.v5_lan_packets.lock().unwrap() = Some(tx);
        rx
    }

    pub fn set_v5_lan_peer(&self, address: Option<SocketAddr>) {
        *self.v5_lan_peer.lock().unwrap() = address;
    }

    pub fn v5_lan_peer(&self) -> Option<SocketAddr> {
        *self.v5_lan_peer.lock().unwrap()
    }

    fn offer_v5_lan_datagram(&self, peer: SocketAddr, data: &[u8]) -> bool {
        let active_peer = self.v5_lan_peer();
        let reserved = active_peer == Some(peer);
        let roam = active_peer.is_some()
            && UdpEnvelopeHeader::from_bytes(data)
                .is_ok_and(|header| header.channel == UdpChannel::UdpPing);
        if data.len() > 1360 || (!reserved && !roam && data.starts_with(&lumadesk_proto::UDP_MAGIC)) {
            return false;
        }
        if let Some(tx) = &*self.v5_lan_packets.lock().unwrap() {
            let _ = tx.try_send((peer, data.to_vec()));
        }
        reserved
    }

    pub fn attach_webrtc_transport(&self) -> mpsc::Receiver<WebRtcDatagram> {
        let (tx, rx) = mpsc::channel(1024);
        *self.webrtc_packets.lock().unwrap() = Some(tx);
        rx
    }

    fn offer_webrtc_datagram(&self, source: SocketAddr, via_turn: bool, data: &[u8]) {
        let guard = self.webrtc_packets.lock().unwrap();
        let Some(sender) = guard.as_ref().filter(|sender| !sender.is_closed()) else { return };
        let relay = if via_turn {
            let Some(addr) = self.live_turn_relay_addr().and_then(|addr| addr.parse().ok()) else { return };
            Some(addr)
        } else {
            None
        };
        let _ = sender.try_send(WebRtcDatagram { source, relay, data: data.to_vec() });
    }

    pub async fn send_webrtc_datagram(&self, source: SocketAddr, target: SocketAddr, data: &[u8]) -> Result<()> {
        let socket = self.shared_udp_socket().context("media UDP socket unavailable")?;
        let relay = self.live_turn_relay_addr().and_then(|addr| addr.parse::<SocketAddr>().ok());
        if relay == Some(source) {
            if !self.turn_mgr.allows_relay_target(target.ip()) {
                return Ok(());
            }
            if let Some((server, packet)) = self.turn_mgr.build_permission_packet(target.ip()) {
                self.turn_mgr.send_relay(&socket, server, &packet).await?;
            }
            if let Some((server, packet)) = self.turn_mgr.register_relayed_peer(target) {
                self.turn_mgr.send_relay(&socket, server, &packet).await?;
            }
            let (server, packet) = self.turn_mgr.wrap_outbound_if_relayed(target, data)
                .context("TURN allocation no longer available")?;
            let is_rtp = data.first().is_some_and(|byte| (128..=191).contains(byte));
            self.turn_mgr.send_relay_packet(&socket, server, &packet, is_rtp).await?;
        } else {
            socket.send_to(data, target).await?;
        }
        Ok(())
    }

    pub fn live_turn_relay_addr(&self) -> Option<String> {
        self.turn_mgr.active_relayed_addr()
    }

    pub fn notify_host_state_changed(&self) {
        self.host_state_changed.notify_one();
    }

    pub fn report_host_mute_failure(&self, error: String) {
        *self.host_mute_failure.lock().unwrap() = Some(error);
        self.notify_host_state_changed();
    }

    pub fn is_turn_relay_active(&self) -> bool {
        self.turn_mgr.is_active()
    }

    pub fn live_stun_public_addr(&self) -> Option<String> {
        self.stun_public_addr.lock().unwrap().clone()
    }

    pub fn live_nat_type(&self) -> String {
        self.nat_type.lock().unwrap().clone()
    }

    pub fn live_verified_wan(&self) -> Option<(String, u64)> {
        self.verified_wan_info.lock().unwrap().clone()
    }

    pub fn live_upnp_public_addr(&self) -> Option<String> {
        self.upnp_public_addr.lock().unwrap().clone()
    }

    pub fn is_tun_bypass_active(&self) -> bool {
        self.shared_udp_socket()
            .is_some_and(|s| s.pinned_if_index().is_some())
    }

    /// Triggers an immediate live `:47990` TUN-bypass + STUN probe and returns a structured
    /// diagnostics snapshot for `POST /api/net-self-test`.
    pub async fn connectivity_self_test_snapshot(
        &self,
    ) -> std::result::Result<serde_json::Value, ConnectivitySelfTestError> {
        let socket = self
            .shared_udp_socket()
            .ok_or(ConnectivitySelfTestError::NetworkUnavailable)?;
        let prev_gen = self.stun_gen.load(Ordering::Acquire);
        self.stun_wake.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.stun_gen.load(Ordering::Acquire) == prev_gen {
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        })
        .await
        .map_err(|_| ConnectivitySelfTestError::ProbeTimedOut)?;
        let inv = collect_host_ip_inventory();
        let settings = self.store.settings();
        let pinned_if = socket.pinned_if_index();
        Ok(serde_json::json!({
            "ok": true,
            "wan_verification": "unverified",
            "lan_ipv4s": inv.lan_ipv4s,
            "tun_proxy_detected": inv.tun_proxy_detected,
            "tun_bypass_active": pinned_if.is_some(),
            "pinned_if_index": pinned_if,
            "media_port": socket.local_port(),
            "stun_public_addr": self.live_stun_public_addr(),
            "stun_reply_count": self.stun_reply_count.load(Ordering::Relaxed),
            "nat_type": self.live_nat_type(),
            "upnp_public_addr": self.live_upnp_public_addr(),
            "signaling_online": self.signaling_online.load(Ordering::Relaxed),
            "turn_mode": settings.turn_mode,
            "turn_server": settings.turn_server_url,
            "turn_relayed_addr": self.live_turn_relay_addr(),
            "turn_active": self.is_turn_relay_active(),
            "turn_transport": self.turn_mgr.active_transport(),
        }))
    }

    pub fn disconnect_active_client(&self) {
        let _ = self.queue_disconnect(DisconnectRequest { confirmation: None });
    }

    pub fn disconnect_and_confirm(&self, timeout: Duration) -> std::result::Result<(), DisconnectError> {
        let deadline = Instant::now() + timeout;
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.queue_disconnect(DisconnectRequest { confirmation: Some((deadline, reply_tx)) })?;
        reply_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|err| match err {
            std::sync::mpsc::RecvTimeoutError::Timeout => DisconnectError::TimedOut,
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                if Instant::now() >= deadline { DisconnectError::TimedOut } else { DisconnectError::Unavailable }
            }
        })
    }

    fn queue_disconnect(&self, request: DisconnectRequest) -> std::result::Result<(), DisconnectError> {
        self.session_command_tx.lock().unwrap().as_ref()
            .ok_or(DisconnectError::Unavailable)?
            .try_send(SessionCommand::Disconnect(request))
            .map_err(|_| DisconnectError::Unavailable)
    }

    pub fn revoke_device_and_confirm(
        &self,
        client_id: &str,
        timeout: Duration,
    ) -> Result<(), RevokeDeviceError> {
        let deadline = Instant::now() + timeout;
        let (reply, outcome) = std::sync::mpsc::channel();
        {
            let commands = self.session_command_tx.lock().unwrap();
            if let Some(sender) = commands.as_ref().filter(|sender| !sender.is_closed()) {
                sender
                    .try_send(SessionCommand::Revoke {
                        client_id: client_id.to_owned(),
                        deadline,
                        reply,
                    })
                    .map_err(|_| RevokeDeviceError::Unavailable)?;
            } else {
                // No session loop can start while its command slot is locked.
                return self.store.revoke_device(client_id).map_err(RevokeDeviceError::SaveFailed);
            }
        }
        outcome
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => RevokeDeviceError::TimedOut,
                std::sync::mpsc::RecvTimeoutError::Disconnected => RevokeDeviceError::Unavailable,
            })?
    }

    pub fn graceful_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(error) = self.disconnect_and_confirm(Duration::from_secs(3)) {
            warn!(?error, "Session cleanup was not confirmed before exit");
            self.disconnect_active_client();
        }
        crate::upnp::cleanup_upnp_mapping();
        disable_privacy_curtain();
        lumadesk_audio::mute::restore_original_audio_endpoint();
        lumadesk_audio::mute::restore_original_mic_endpoint();
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        let shutdown = self.turn_shutdown.lock().unwrap().take();
        if let Some(shutdown) = shutdown {
            let (ack, released) = std::sync::mpsc::channel();
            if shutdown.try_send(ack).is_ok() && released.recv_timeout(Duration::from_secs(8)).is_err() {
                warn!("TURN relay shutdown did not finish before exit");
            }
        }
    }

    /// Exposes the bound shared single-UDP socket (47990) for STUN & WAN hole punching (M5).
    pub fn shared_udp_socket(&self) -> Option<Arc<DualUdpSocket>> {
        self.udp_socket_ref.lock().unwrap().clone()
    }

    pub async fn run(self: Arc<Self>) -> Result<()> {
        let settings = self.store.state().settings;
        // Stage 1: Bonjour hot-reloader automatically re-registers TXT records on Wi-Fi/hotspot switch
        spawn_bonjour_hot_reloader(
            self.store.clone(),
            self.gpu_name.clone(),
            self.bonjour_active.clone(),
        );
        spawn_lan_discovery(self.store.clone(), self.gpu_name.clone());

        let udp_socket = DualUdpSocket::bind(settings.media_port)
            .with_context(|| format!("Failed to bind single UDP port {}", settings.media_port))?;
        *self.udp_socket_ref.lock().unwrap() = Some(udp_socket.clone());

        // Phase 2: Background UPnP-IGD port mapper over physical LAN IPv4
        crate::upnp::spawn_upnp_mapper(self.store.clone(), self.upnp_public_addr.clone());

        // Phase 1: Live :47990 STUN NAT classifier with direct IP_UNICAST_IF physical-NIC TUN bypass
        let (stun_resp_tx, mut stun_resp_rx) = mpsc::channel::<SocketAddr>(32);
        let active_stun_txs: Arc<Mutex<Vec<[u8; 12]>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let stun_sock = udp_socket.clone();
            let stun_store = self.store.clone();
            let stun_addr_out = self.stun_public_addr.clone();
            let nat_type_out = self.nat_type.clone();
            let stun_replies_out = self.stun_reply_count.clone();
            let stun_gen_out = self.stun_gen.clone();
            let stun_wake = self.stun_wake.clone();
            let stun_txs_ref = active_stun_txs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut ticker = tokio::time::interval(Duration::from_secs(60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {}
                        _ = stun_wake.notified() => {}
                    }
                    let (tun_active, pinned_if) = stun_sock.apply_tun_bypass_if_needed();
                    let servers = stun_store.state().settings.stun_servers;
                    while stun_resp_rx.try_recv().is_ok() {}
                    send_stun_probes_on_socket(&stun_sock, &servers, &stun_txs_ref).await;
                    let mut mapped: Vec<SocketAddr> = Vec::new();
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(1600);
                    while tokio::time::Instant::now() < deadline && mapped.len() < 4 {
                        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                        match tokio::time::timeout(rem, stun_resp_rx.recv()).await {
                            Ok(Some(addr)) => {
                                mapped.push(addr);
                            }
                            _ => break,
                        }
                    }
                    let nat = classify_nat(&mapped);
                    let pub_addr = mapped.first().map(|a| a.to_string());
                    info!(
                        "Live :{} STUN probe: public={:?}, nat={:?} (replies={}, tun={}, bypass_if={:?})",
                        stun_sock.local_port(),
                        pub_addr,
                        nat,
                        mapped.len(),
                        tun_active,
                        pinned_if
                    );
                    *stun_addr_out.lock().unwrap() = pub_addr;
                    *nat_type_out.lock().unwrap() = nat.label().to_string();
                    stun_replies_out.store(mapped.len() as u32, Ordering::Relaxed);
                    stun_gen_out.fetch_add(1, Ordering::Release);
                }
            });
        }

        // Stage 4 (Route 3A · BYOR): Shared-socket TURN relay lifecycle daemon
        let (turn_ctrl_tx, turn_ctrl_rx) = mpsc::channel::<(SocketAddr, TurnMessage)>(32);
        let (stream_tx, stream_rx) = mpsc::channel(256);
        let turn_shutdown = spawn_turn_relay_daemon(
            self.store.clone(),
            udp_socket.clone(),
            self.turn_mgr.clone(),
            turn_ctrl_rx,
            stream_tx,
        );
        *self.turn_shutdown.lock().unwrap() = Some(turn_shutdown);

        spawn_emqx_signaling_daemon(
            self.store.clone(),
            udp_socket.clone(),
            self.stun_public_addr.clone(),
            self.upnp_public_addr.clone(),
            self.nat_type.clone(),
            self.signaling_online.clone(),
            self.turn_mgr.clone(),
        );

        info!(
            "Strata V5 Single-UDP Host listening on UDP :{} (all control/media/input/ARQ/STUN), GPU={}, ID={}",
            settings.media_port,
            self.gpu_name,
            self.store.identity().fingerprint()
        );

        self.run_udp_loop(udp_socket, stun_resp_tx, active_stun_txs, turn_ctrl_tx, stream_rx).await
    }

    async fn run_udp_loop(
        &self,
        udp_socket: Arc<DualUdpSocket>,
        stun_resp_tx: mpsc::Sender<SocketAddr>,
        active_stun_txs: Arc<Mutex<Vec<[u8; 12]>>>,
        turn_ctrl_tx: mpsc::Sender<(SocketAddr, TurnMessage)>,
        mut stream_frames: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    ) -> Result<()> {
        let (commands, mut session_commands) = mpsc::channel::<SessionCommand>(4);
        *self.session_command_tx.lock().unwrap() = Some(commands);

        let (clip_tx, mut clip_rx) = mpsc::channel::<(u32, OutboundClipboard)>(16);

        let mut pending_sessions: HashMap<u32, PendingSession> = HashMap::new();
        let mut active_session: Option<Arc<ActiveSession>> = None;
        let mut closed_sessions = VecDeque::<ClosedSession>::new();
        let mut rate_limiter = AuthRateLimiter::new();

        let mut buf4 = vec![0u8; 65536];
        let mut buf6 = vec![0u8; 65536];
        let mut arq_tick = tokio::time::interval(Duration::from_millis(20));
        arq_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = self.host_state_changed.notified() => {
                    let failure = self.host_mute_failure.lock().unwrap().take();
                    if let Some(sess) = active_session.as_ref() {
                        self.reap_terminals(sess);
                        if !self.store.settings().mic_passthrough {
                            if let Some(report) = sess.microphone.lock().unwrap().disable_if_active() {
                                send_mic_report(sess, report);
                            }
                        }
                        if let Some(error) = failure {
                            queue_host_mute_failure(sess, error);
                        }
                        queue_host_state(sess, &self.store);
                        flush_active_arq(sess, &udp_socket, &self.turn_mgr).await;
                    }
                }
                Some(command) = session_commands.recv() => {
                    match command {
                        SessionCommand::Disconnect(request) => {
                            if request.confirmation.as_ref().is_some_and(|(deadline, _)| Instant::now() >= *deadline) {
                                continue;
                            }
                            let closing = if let Some(sess) = active_session.take() {
                                info!("Force-disconnecting active session {}", sess.session_id);
                                self.teardown_session(sess, &udp_socket, true).await.closing_terminals
                            } else {
                                Vec::new()
                            };
                            if let Some((deadline, reply)) = request.confirmation {
                                if closing.is_empty() {
                                    let _ = reply.send(());
                                } else {
                                    tokio::spawn(async move {
                                        let stopped = tokio::time::timeout_at(deadline.into(), async {
                                            for mut completion in closing { let _ = completion.changed().await; }
                                        }).await;
                                        if stopped.is_ok() { let _ = reply.send(()); }
                                    });
                                }
                            }
                        }
                        SessionCommand::Revoke { client_id, deadline, reply } => {
                            if Instant::now() >= deadline {
                                let _ = reply.send(Err(RevokeDeviceError::TimedOut));
                                continue;
                            }
                            if let Err(error) = self.store.revoke_device(&client_id) {
                                let _ = reply.send(Err(RevokeDeviceError::SaveFailed(error)));
                                continue;
                            }
                            pending_sessions.retain(|_, pending| pending.client_id != client_id);
                            if active_session.as_ref().is_some_and(|session| session.client_id == client_id) {
                                if let Some(session) = active_session.take() {
                                    self.teardown_session(session, &udp_socket, true).await;
                                }
                            }
                            self.store.record_audit("pairing_revoked", &client_id, "Revoked by the local host");
                            let _ = reply.send(Ok(()));
                        }
                    }
                }
                Some((sid, clip_item)) = clip_rx.recv() => {
                    if let Some(ref sess) = active_session {
                        self.reap_terminals(sess);
                        if sess.session_id == sid && self.store.state().settings.allow_clipboard {
                            let encoded = match clip_item {
                                OutboundClipboard::Text(clip_text) => encode_control_payload(
                                    ControlMsgType::ClipboardSync,
                                    &ClipboardSync { text: clip_text },
                                ),
                                OutboundClipboard::ImagePng(png) => encode_control_payload(
                                    ControlMsgType::ImageClipboardSync,
                                    &ImageClipboardSync {
                                        png_b64: base64::engine::general_purpose::STANDARD.encode(png),
                                    },
                                ),
                            };
                            if let Ok(payload) = encoded {
                                sess.arq_control.lock().unwrap().queue_message(&payload);
                                flush_active_arq(sess, &udp_socket, &self.turn_mgr).await;
                            }
                        }
                    }
                }
                _ = arq_tick.tick() => {
                    let now = Instant::now();
                    if !self.turn_mgr.is_enabled() && active_session.as_ref().is_some_and(|session| session.route().via_turn) {
                        if let Some(session) = active_session.take() {
                            info!("Ending relayed session because TURN was disabled");
                            self.teardown_session(session, &udp_socket, false).await;
                        }
                    }
                    // Prune expired pending handshakes (>15s)
                    pending_sessions.retain(|_, p| now.duration_since(p.created_at) < Duration::from_secs(15));
                    closed_sessions.retain(|session| session.expires_at > now);
                    // Retransmit / flush pending ARQ responses (e.g. AuthResponse)
                    for pend in pending_sessions.values_mut() {
                        flush_pending_arq(pend, &udp_socket, &self.turn_mgr).await;
                    }
                    // Flush active session ARQ streams + check watchdogs
                    let mut should_drop = false;
                    if let Some(ref sess) = active_session {
                        if self.store.state().settings.allow_file_transfer {
                            queue_download_message(sess);
                        } else {
                            cancel_download(sess);
                        }
                        let stopped = {
                            let mut worker = sess.stream_worker.lock().unwrap();
                            if worker.as_ref().is_some_and(|w| w.stop_flag.load(Ordering::Relaxed)) {
                                worker.take()
                            } else {
                                None
                            }
                        };
                        if stopped.is_some() {
                            drop(stopped);
                            queue_stream_error(sess, "视频串流已停止，请重新开始串流");
                        }
                        flush_active_arq(sess, &udp_socket, &self.turn_mgr).await;
                        let idle_ms = now_ms().saturating_sub(sess.last_rx_unix_ms.load(Ordering::Relaxed));
                        if idle_ms > 3_000
                            && !sess.input_idle_released.load(Ordering::Relaxed)
                            && sess.input_tx.try_send(InputTaskCmd::ReleaseAll).is_ok()
                        {
                            warn!("Session {} idle >3s, releasing held input keys safely", sess.session_id);
                            sess.input_idle_released.store(true, Ordering::Relaxed);
                        }
                        if let Some(report) = sess.microphone.lock().unwrap().poll_state() {
                            send_mic_report(sess, report);
                        }
                        if idle_ms > 20_000 {
                            warn!("Session {} timed out after {}ms without UDP packets", sess.session_id, idle_ms);
                            should_drop = true;
                        }
                    }
                    if should_drop {
                        if let Some(sess) = active_session.take() {
                            self.teardown_session(sess, &udp_socket, false).await;
                        }
                    }
                }
                recv_res = recv_host_packet(&udp_socket, &mut buf4, &mut buf6, &mut stream_frames) => {
                    let Ok((raw_len, raw_peer, from_v6, stream)) = recv_res else {
                        continue;
                    };
                    let buf: &[u8] = stream.as_deref().unwrap_or(if from_v6 { &buf6 } else { &buf4 });
                    // Stage 4 (Route 3A): Demux RFC 5766 TURN ChannelData / Control / DataIndication ONLY
                    // when the datagram originates from our configured TURN server (note: V5 UDP_MAGIC "LD"
                    // is 0x4C44 which overlaps 0x4000..=0x7FFF ChannelData, so source-addr check is mandatory!).
                    let mut unwrapped_owned: Option<Vec<u8>> = None;
                    let mut peer = canonical_socket_addr(raw_peer);
                    let shutting_down = self.shutting_down.load(Ordering::Acquire);
                    let from_turn_server = self.turn_mgr.is_from_server(raw_peer, stream.is_some());
                    if stream.is_some() && !from_turn_server { continue; }
                    if from_turn_server {
                        if let Some((ch, inner)) = parse_channel_data(&buf[..raw_len]) {
                            if shutting_down || !self.turn_mgr.is_enabled() { continue; }
                            if let Some(relayed_peer) = self.turn_mgr.lookup_channel_peer(ch) {
                                peer = relayed_peer;
                                unwrapped_owned = Some(inner.to_vec());
                            } else {
                                continue;
                            }
                        } else if is_turn_control_or_indication(&buf[..raw_len]) {
                            if let Some(msg) = parse_turn_message(&buf[..raw_len]) {
                                match msg {
                                    TurnMessage::DataIndication { peer_addr, data } => {
                                        if shutting_down || !self.turn_mgr.is_enabled() { continue; }
                                        // Auto-upgrade this relayed peer to 4-byte ChannelData framing
                                        if let Some((turn_srv, bind_pkt)) = self.turn_mgr.register_relayed_peer(peer_addr) {
                                            let _ = self.turn_mgr.send_relay(&udp_socket, turn_srv, &bind_pkt).await;
                                        }
                                        peer = peer_addr;
                                        unwrapped_owned = Some(data);
                                    }
                                    other => {
                                        let _ = turn_ctrl_tx.try_send((raw_peer, other));
                                        continue;
                                    }
                                }
                            } else {
                                continue;
                            }
                        }
                    } else if is_turn_control_or_indication(&buf[..raw_len]) {
                        // Also allow initial Allocate responses before turn_mgr installs its active server_addr
                        if let Some(msg) = parse_turn_message(&buf[..raw_len]) {
                            let _ = turn_ctrl_tx.try_send((raw_peer, msg));
                        }
                        continue;
                    } else if is_stun_packet(&buf[..raw_len]) {
                        // Intercept RFC 5389 STUN Binding Responses sharing UDP 47990 with strict tx_id verification
                        let mut txs = active_stun_txs.lock().unwrap();
                        let matched = txs.iter().position(|tx| {
                            parse_stun_binding_response(&buf[..raw_len], Some(tx)).is_ok()
                        }).and_then(|idx| {
                            let tx = txs.swap_remove(idx);
                            parse_stun_binding_response(&buf[..raw_len], Some(&tx)).ok()
                        });
                        drop(txs);
                        if let Some(mapped) = matched {
                            let _ = stun_resp_tx.try_send(mapped);
                        } else if !shutting_down {
                            self.offer_webrtc_datagram(peer, false, &buf[..raw_len]);
                        }
                        continue;
                    }

                    // TURN control responses above must still reach the release worker.
                    if shutting_down {
                        continue;
                    }
                    let via_turn = unwrapped_owned.is_some();
                    let pkt_slice: &[u8] = match unwrapped_owned {
                        Some(ref v) => v.as_slice(),
                        None => &buf[..raw_len],
                    };
                    if !via_turn && self.offer_v5_lan_datagram(peer, pkt_slice) {
                        continue;
                    }
                    if !pkt_slice.starts_with(&lumadesk_proto::UDP_MAGIC) {
                        self.offer_webrtc_datagram(peer, via_turn, pkt_slice);
                        continue;
                    }
                    let len = pkt_slice.len();
                    if len < UDP_HEADER_LEN {
                        continue;
                    }
                    let Ok(hdr) = UdpEnvelopeHeader::from_bytes(pkt_slice) else {
                        continue;
                    };

                    match hdr.channel {
                        UdpChannel::PunchProbe => {
                            // Single-UDP hole punching echo: immediately bounce back to peer
                            let echo = build_plain_udp_packet(hdr.session_id, UdpChannel::PunchProbe, hdr.seq, &pkt_slice[UDP_HEADER_LEN..len]);
                            send_udp_or_turn(&udp_socket, &self.turn_mgr, peer, via_turn, &echo).await;
                        }
                        UdpChannel::HandshakePlain => {
                            self.handle_handshake_plain(
                                &pkt_slice[UDP_HEADER_LEN..len],
                                peer,
                                via_turn,
                                &udp_socket,
                                &mut pending_sessions,
                            )
                            .await;
                        }
                        UdpChannel::SessionClose => {
                            if let Some(closed) = closed_sessions.iter_mut().find(|session| {
                                session.session_id == hdr.session_id && session.peer == peer
                                    && session.via_turn == via_turn && session.expires_at > Instant::now()
                            }) {
                                if let Ok((header, body)) = open_udp_packet(&closed.cipher, DIRECTION_C2S, pkt_slice) {
                                    if body == SESSION_CLOSE_REQUEST && closed.request_replay.check_and_accept(header.seq) {
                                        closed.confirm(&udp_socket, &self.turn_mgr).await;
                                    }
                                    continue;
                                }
                            }
                            let Some(sess) = active_session.as_ref().filter(|sess| {
                                sess.session_id == hdr.session_id && sess.route().via_turn == via_turn
                            }) else { continue };
                            let Ok((header, body)) = open_udp_packet(&sess.cipher, DIRECTION_C2S, pkt_slice) else {
                                continue;
                            };
                            if body != SESSION_CLOSE_REQUEST {
                                continue;
                            }
                            let mut request_replay = ReplayWindow::default();
                            if !request_replay.check_and_accept(header.seq) {
                                continue;
                            }
                            let mut closed = ClosedSession {
                                session_id: sess.session_id,
                                peer,
                                via_turn,
                                cipher: sess.cipher.clone(),
                                request_replay,
                                next_reply_seq: 1,
                                expires_at: Instant::now(),
                                cleanup: SessionCleanup { closing_terminals: Vec::new(), audio_restored: true },
                            };
                            if let Some(sess) = active_session.take() {
                                closed.cleanup = self.teardown_session(sess, &udp_socket, false).await;
                                closed.expires_at = Instant::now() + Duration::from_secs(4);
                                closed.confirm(&udp_socket, &self.turn_mgr).await;
                                if closed_sessions.len() >= 16 {
                                    closed_sessions.pop_front();
                                }
                                closed_sessions.push_back(closed);
                            }
                        }
                        _ => {
                            // Route to active session first
                            if let Some(ref sess) = active_session {
                                if sess.session_id == hdr.session_id {
                                    let disconnect_requested = self
                                        .handle_active_udp_packet(sess, pkt_slice, peer, via_turn, &udp_socket)
                                        .await;
                                    if disconnect_requested {
                                        if let Some(s) = active_session.take() {
                                            self.teardown_session(s, &udp_socket, false).await;
                                        }
                                    }
                                    continue;
                                }
                            }

                            // Otherwise check pending sessions awaiting encrypted ARQ AuthRequest
                            if hdr.channel == UdpChannel::ReliableControl {
                                if let Some(promoted) = self
                                    .handle_pending_auth_packet(
                                        hdr.session_id,
                                        pkt_slice,
                                        peer,
                                        via_turn,
                                        &udp_socket,
                                        &mut pending_sessions,
                                        &mut rate_limiter,
                                        clip_tx.clone(),
                                    )
                                    .await
                                {
                                    if let Some(prev) = active_session.take() {
                                        self.teardown_session(prev, &udp_socket, true).await;
                                    }
                                    let route = promoted.route();
                                    let client_ip = route.peer.ip();
                                    self.store.update_telemetry(|t| {
                                        t.connected = true;
                                        t.client_name = Some(promoted.client_name.clone());
                                        t.client_addr = Some(client_ip.to_string());
                                        t.transport = Some(if route.via_turn {
                                            SessionTransport::Relay
                                        } else {
                                            SessionTransport::Direct
                                        });
                                    });
                                    #[cfg(test)]
                                    if let Some(observer) = self.paired_media_session.lock().unwrap().take() {
                                        let _ = observer.send(promoted.clone());
                                    }
                                    queue_host_state(&promoted, &self.store);
                                    flush_active_arq(&promoted, &udp_socket, &self.turn_mgr).await;
                                    active_session = Some(promoted);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    async fn handle_handshake_plain(
        &self,
        payload: &[u8],
        peer: SocketAddr,
        via_turn: bool,
        udp_socket: &DualUdpSocket,
        pending_sessions: &mut HashMap<u32, PendingSession>,
    ) {
        let Ok((msg_type, body)) = decode_control_payload(payload) else {
            return;
        };
        if msg_type != ControlMsgType::ClientHello {
            return;
        }
        let Ok(client_hello) = serde_json::from_slice::<ClientHello>(body) else {
            return;
        };

        // Retransmission deduplication: if same peer+ephemeral key retries within 15s, re-send cached ServerHello
        if let Some(existing) = pending_sessions
            .values_mut()
            .find(|p| p.peer == peer && p.via_turn == via_turn && p.client_eph_b64 == client_hello.ephemeral_pubkey_b64)
        {
            send_udp_or_turn(udp_socket, &self.turn_mgr, peer, via_turn, &existing.cached_server_hello_pkt)
                .await;
            return;
        }

        let host_state = self.store.state();
        let identity = self.store.identity();

        // Protocol version negotiation
        let compatible = client_hello.protocol_version >= MIN_SUPPORTED_VERSION
            && client_hello.min_supported_version <= PROTOCOL_VERSION;
        if !compatible {
            let incompatible_hello = ServerHello {
                protocol_version: PROTOCOL_VERSION,
                min_supported_version: MIN_SUPPORTED_VERSION,
                compatible: false,
                incompatible_reason: Some(format!(
                    "协议版本不兼容 (Host v{}, Client v{})，请升级到最新版本",
                    PROTOCOL_VERSION, client_hello.protocol_version
                )),
                host_id: host_state.host_id,
                device_code: host_state.device_code,
                host_name: host_state.host_name,
                session_id: 0,
                ephemeral_pubkey_b64: String::new(),
                salt_b64: String::new(),
                identity_pubkey_b64: base64::engine::general_purpose::STANDARD
                    .encode(identity.public_bytes()),
                handshake_sig_b64: String::new(),
                pairing_required: true,
                capabilities: self.host_capabilities(&host_state.settings),
            };
            if let Ok(sh_payload) =
                encode_control_payload(ControlMsgType::ServerHello, &incompatible_hello)
            {
                let pkt = build_plain_udp_packet(0, UdpChannel::HandshakePlain, 1, &sh_payload);
                send_udp_or_turn(udp_socket, &self.turn_mgr, peer, via_turn, &pkt).await;
            }
            return;
        }

        let Ok(peer_pub_vec) =
            base64::engine::general_purpose::STANDARD.decode(&client_hello.ephemeral_pubkey_b64)
        else {
            return;
        };
        let Ok(peer_pub) = <[u8; 32]>::try_from(peer_pub_vec) else {
            return;
        };

        let server_kp = EphemeralKeyPair::generate();
        let salt = random_bytes::<16>();
        let Ok(session_key) = server_kp.derive_session_key(&peer_pub, &salt) else {
            return;
        };
        let cipher = SessionCipher::new(&session_key);
        let sig = identity.sign_handshake(&peer_pub, &server_kp.public, &salt);

        let mut session_id: u32 = rand::thread_rng().gen_range(1..u32::MAX);
        while pending_sessions.contains_key(&session_id) {
            session_id = rand::thread_rng().gen_range(1..u32::MAX);
        }

        let already_paired = host_state
            .paired_devices
            .iter()
            .any(|d| d.client_id == client_hello.client_id);

        let server_hello = ServerHello {
            protocol_version: PROTOCOL_VERSION,
            min_supported_version: MIN_SUPPORTED_VERSION,
            compatible: true,
            incompatible_reason: None,
            host_id: host_state.host_id,
            device_code: host_state.device_code,
            host_name: host_state.host_name,
            session_id,
            ephemeral_pubkey_b64: base64::engine::general_purpose::STANDARD
                .encode(server_kp.public),
            salt_b64: base64::engine::general_purpose::STANDARD.encode(salt),
            identity_pubkey_b64: base64::engine::general_purpose::STANDARD
                .encode(identity.public_bytes()),
            handshake_sig_b64: base64::engine::general_purpose::STANDARD.encode(sig),
            pairing_required: !already_paired,
            capabilities: self.host_capabilities(&host_state.settings),
        };

        let Ok(sh_payload) = encode_control_payload(ControlMsgType::ServerHello, &server_hello)
        else {
            return;
        };
        let pkt = build_plain_udp_packet(
            session_id,
            UdpChannel::HandshakePlain,
            client_hello.nonce_id as u64,
            &sh_payload,
        );
        send_udp_or_turn(udp_socket, &self.turn_mgr, peer, via_turn, &pkt).await;

        // Bound pending table size to defend against handshake flooding
        if pending_sessions.len() >= 16 {
            if let Some(oldest_id) = pending_sessions
                .iter()
                .min_by_key(|(_, p)| p.created_at)
                .map(|(&id, _)| id)
            {
                pending_sessions.remove(&oldest_id);
            }
        }

        info!(
            "HandshakePlain from '{}' ({}) @ {} -> issued session_id={}",
            client_hello.client_name, client_hello.client_id, peer, session_id
        );

        pending_sessions.insert(
            session_id,
            PendingSession {
                via_turn,
                session_id,
                client_id: client_hello.client_id,
                client_name: client_hello.client_name,
                platform: client_hello.platform,
                supports_host_state_sync: client_hello.supports_host_state_sync,
                client_eph_b64: client_hello.ephemeral_pubkey_b64,
                cached_server_hello_pkt: pkt,
                peer,
                cipher,
                tx_seq: ChannelSeqCounters::new(),
                replay_windows: HashMap::new(),
                arq_control: ArqStreamEngine::new(STREAM_CONTROL),
                created_at: Instant::now(),
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_pending_auth_packet(
        &self,
        session_id: u32,
        datagram: &[u8],
        peer: SocketAddr,
        via_turn: bool,
        udp_socket: &Arc<DualUdpSocket>,
        pending_sessions: &mut HashMap<u32, PendingSession>,
        rate_limiter: &mut AuthRateLimiter,
        clip_tx: mpsc::Sender<(u32, OutboundClipboard)>,
    ) -> Option<Arc<ActiveSession>> {
        let pend = pending_sessions.get_mut(&session_id)?;
        if pend.via_turn != via_turn {
            return None;
        }
        let Ok((hdr, pt)) = open_udp_packet(&pend.cipher, DIRECTION_C2S, datagram) else {
            return None;
        };
        let rw = pend.replay_windows.entry(hdr.channel as u8).or_default();
        if !rw.check_and_accept(hdr.seq) {
            return None;
        }
        pend.peer = peer;

        let Ok(arq) = ArqPacket::decode(&pt) else {
            return None;
        };
        if arq.stream_id != STREAM_CONTROL {
            return None;
        }
        let msgs = pend.arq_control.on_receive(arq);
        if msgs.is_empty() {
            flush_pending_arq(pend, udp_socket, &self.turn_mgr).await;
            return None;
        }

        let mut promoted_info = None;

        for raw in msgs {
            let Ok((mtype, mbody)) = decode_control_payload(&raw) else {
                continue;
            };
            if mtype != ControlMsgType::AuthRequest {
                continue;
            }
            let Ok(auth_req) = serde_json::from_slice::<AuthRequest>(mbody) else {
                continue;
            };

            let ip_key = peer.ip().to_string();
            let host_settings = self.store.state().settings;

            if !host_settings.allow_remote_control {
                let resp = AuthResponse {
                    ok: false,
                    auth_token: None,
                    session_id: 0,
                    displays: Vec::new(),
                    error_code: Some("ERR_DISABLED".into()),
                    retry_after_s: None,
                    error: Some("电脑端已关闭「允许远程控制本机」".into()),
                    session_close_confirmation: false,
                    mic_uplink_status: false,
                    terminal_status: false,
                };
                if let Ok(p) = encode_control_payload(ControlMsgType::AuthResponse, &resp) {
                    pend.arq_control.queue_message(&p);
                }
                self.store
                    .record_audit("auth_rejected", &ip_key, "remote control disabled");
                continue;
            }

            if let Err(retry_s) = rate_limiter.check(&ip_key) {
                let resp = AuthResponse {
                    ok: false,
                    auth_token: None,
                    session_id: 0,
                    displays: Vec::new(),
                    error_code: Some("ERR_RATE_LIMITED".into()),
                    retry_after_s: Some(retry_s),
                    error: Some(format!("配对码错误次数过多，请 {retry_s} 秒后再试")),
                    session_close_confirmation: false,
                    mic_uplink_status: false,
                    terminal_status: false,
                };
                if let Ok(p) = encode_control_payload(ControlMsgType::AuthResponse, &resp) {
                    pend.arq_control.queue_message(&p);
                }
                self.store.record_audit(
                    "auth_rate_limited",
                    &ip_key,
                    format!("retry_after={retry_s}s"),
                );
                continue;
            }

            let mut authed = false;
            let mut issued_token = None;

            if let Some(ref tok) = auth_req.auth_token {
                if self.store.verify_token(&pend.client_id, tok) {
                    authed = true;
                    issued_token = Some(tok.clone());
                }
            }
            if !authed {
                if let Some(ref pin) = auth_req.pin {
                    if self.store.verify_pin(pin) {
                        authed = true;
                        issued_token = Some(self.store.register_paired_device(
                            pend.client_id.clone(),
                            pend.client_name.clone(),
                            pend.platform.clone(),
                        ));
                    }
                }
            }

            if !authed {
                let cooldown = rate_limiter.record_failure(&ip_key);
                let (code, err_msg) = if let Some(s) = cooldown {
                    (
                        "ERR_RATE_LIMITED".to_string(),
                        format!("配对码错误，已触发防爆破保护，请 {s} 秒后再试"),
                    )
                } else {
                    ("ERR_BAD_PIN".to_string(), "配对码错误或设备未授权".to_string())
                };
                let resp = AuthResponse {
                    ok: false,
                    auth_token: None,
                    session_id: 0,
                    displays: Vec::new(),
                    error_code: Some(code),
                    retry_after_s: cooldown,
                    error: Some(err_msg),
                    session_close_confirmation: false,
                    mic_uplink_status: false,
                    terminal_status: false,
                };
                if let Ok(p) = encode_control_payload(ControlMsgType::AuthResponse, &resp) {
                    pend.arq_control.queue_message(&p);
                }
                self.store.record_audit(
                    "auth_failed",
                    &ip_key,
                    format!("client='{}' cooldown={:?}", pend.client_name, cooldown),
                );
                continue;
            }

            rate_limiter.record_success(&ip_key);
            let displays = enumerate_displays().unwrap_or_default();
            let display_infos: Vec<_> = displays.iter().map(|d| d.info.clone()).collect();
            let resp = AuthResponse {
                ok: true,
                auth_token: issued_token.clone(),
                session_id,
                displays: display_infos,
                error_code: None,
                retry_after_s: None,
                error: None,
                session_close_confirmation: true,
                mic_uplink_status: true,
                terminal_status: true,
            };
            if let Ok(p) = encode_control_payload(ControlMsgType::AuthResponse, &resp) {
                pend.arq_control.queue_message(&p);
            }
            promoted_info = Some((displays, auth_req.relay_uses_stream == Some(true)));
            break;
        }

        flush_pending_arq(pend, udp_socket, &self.turn_mgr).await;

        let (displays, peer_relay_uses_stream) = promoted_info?;
        let pend = pending_sessions.remove(&session_id)?;

        info!(
            "Authenticated '{}' ({}) session_id={} over Single-UDP @ {}",
            pend.client_name, pend.client_id, session_id, peer
        );
        self.store.record_audit(
            "auth_success",
            peer.ip().to_string(),
            format!("client='{}' session={}", pend.client_name, session_id),
        );

        let active_display_rect = Arc::new(Mutex::new(
            displays.first().map(|d| d.rect).unwrap_or_default(),
        ));
        let (input_tx, mut input_rx) = mpsc::channel::<InputTaskCmd>(512);

        let clip_stop = Arc::new(AtomicBool::new(false));
        let last_remote_clip = Arc::new(Mutex::new(String::new()));
        let last_remote_img_hash = Arc::new(Mutex::new([0u8; 32]));
        spawn_clipboard_watcher(
            clip_stop.clone(),
            self.store.clone(),
            last_remote_clip.clone(),
            last_remote_img_hash.clone(),
            move |item| {
                let _ = clip_tx.try_send((session_id, item));
            },
        );

        let session = Arc::new(ActiveSession {
            supports_host_state_sync: pend.supports_host_state_sync,
            session_id,
            client_id: pend.client_id,
            client_name: pend.client_name,
            cipher: pend.cipher,
            route: Mutex::new(SessionRoute { peer, via_turn }),
            peer_relay_uses_stream,
            direct_upgrade: Mutex::new(DirectUpgrade {
                expires_at: Instant::now() + Duration::from_secs(17),
                candidates: VecDeque::new(),
                committed: None,
            }),
            tx_seq: pend.tx_seq,
            replay_windows: Mutex::new(pend.replay_windows),
            arq_control: Mutex::new(pend.arq_control),
            arq_file: Mutex::new(ArqStreamEngine::new(STREAM_FILE)),
            arq_terminal: Mutex::new(ArqStreamEngine::new(STREAM_TERMINAL)),
            keyframe_requested: AtomicBool::new(false),
            recovery: Mutex::new(FrameRecovery::default()),
            next_video_frame_id: AtomicU32::new(1),
            next_audio_frame_id: AtomicU32::new(1),
            last_stream_req: Mutex::new(None),
            network_feedback: Mutex::new(None),
            cursor_seq: AtomicU32::new(1),
            last_rx_unix_ms: AtomicU64::new(now_ms()),
            microphone: Mutex::new(MicUplinkController::default()),
            input_idle_released: AtomicBool::new(false),
            input_tx,
            input_worker: Mutex::new(None),
            recent_shards: Mutex::new(RecentShardsCache::new()),
            active_display_rect,
            stream_worker: Mutex::new(None),
            stream_gen: AtomicU64::new(0),
            stream_op_lock: Arc::new(tokio::sync::Mutex::new(())),
            thumbnail_cache: Mutex::new(None),
            thumbnail_inflight: AtomicBool::new(false),
            file_manager: Mutex::new(FileTransferManager::new()),
            file_download: Mutex::new(None),
            terminals: Mutex::new(HashMap::new()),
            closing_terminals: Mutex::new(Vec::new()),
            clip_stop,
            last_remote_clip,
            last_remote_img_hash,
        });
        let session_ref = Arc::downgrade(&session);
        let rect_ref = session.active_display_rect.clone();
        let socket = udp_socket.clone();
        let relay = self.turn_mgr.clone();
        let store = self.store.clone();
        #[cfg(test)]
        let input_release_observer = self.input_release_observer.lock().unwrap().clone();
        #[cfg(test)]
        let native_input_probe = self
            .native_controller_fixture
            .as_ref()
            .and_then(|fixture| fixture.input.clone());
        let mut input_revocations = store.watch_input_revocations();
        let input_worker = tokio::spawn(async move {
            let release = |injector: &mut InputInjector, gamepad: &mut Option<VirtualGamepadBridge>| {
                injector.release_all();
                *gamepad = None;
                #[cfg(test)]
                if let Some(observer) = &input_release_observer {
                    let _ = observer.send(());
                }
            };
            let mut released_epoch = *input_revocations.borrow_and_update();
            let mut injector = InputInjector::new(*rect_ref.lock().unwrap());
            let mut gamepad: Option<VirtualGamepadBridge> = None;
            let mut last_attempt = None::<Instant>;
            let mut last_uipi_notice = None::<Instant>;
            let mut last_pad_input = Instant::now();
            let mut last_rumble = Instant::now();
            let mut haptics = (0, 0);
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    change = input_revocations.changed() => {
                        if change.is_err() {
                            break;
                        }
                        released_epoch = *input_revocations.borrow_and_update();
                        release(&mut injector, &mut gamepad);
                    }
                    cmd = input_rx.recv() => match cmd {
                        Some(InputTaskCmd::Events { epoch, events }) => {
                            let current_epoch = *input_revocations.borrow_and_update();
                            if released_epoch != current_epoch {
                                released_epoch = current_epoch;
                                release(&mut injector, &mut gamepad);
                            }
                            if epoch != current_epoch || store.input_epoch_if_allowed() != Some(epoch) {
                                continue;
                            }
                            #[cfg(test)]
                            if let Some(probe) = &native_input_probe {
                                let _ = probe.send(events);
                                continue;
                            }
                            let Some(sess) = session_ref.upgrade() else { break };
                            injector.set_display_rect(*sess.active_display_rect.lock().unwrap());
                            // Coalesce contiguous non-gamepad events so multi-touch fingers inject in ONE atomic frame.
                            let mut non_gamepad_batch: Vec<InputEvent> = Vec::new();
                            let flush_non_gamepad = |batch: &mut Vec<InputEvent>,
                                                     inj: &mut InputInjector,
                                                     uipi_last: &mut Option<Instant>| {
                                if batch.is_empty() {
                                    return;
                                }
                                inj.apply_events(batch);
                                batch.clear();
                                if inj.take_uipi_blocked()
                                    && uipi_last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
                                {
                                    *uipi_last = Some(Instant::now());
                                    let notice = lumadesk_proto::control::HostNoticeMsg {
                                        code: "ERR_UIPI_BLOCKED".into(),
                                        message: "当前前景窗口为管理员权限，请以管理员身份运行 Strata Remote 电脑端以控制该窗口".into(),
                                    };
                                    if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
                                        sess.arq_control.lock().unwrap().queue_message(&payload);
                                    }
                                }
                            };
                            for event in events {
                                let InputEvent::GamepadState { buttons, lt, rt, lx, ly, rx, ry } = event else {
                                    non_gamepad_batch.push(event);
                                    continue;
                                };
                                flush_non_gamepad(&mut non_gamepad_batch, &mut injector, &mut last_uipi_notice);
                                let report = XUsbReport {
                                    buttons, left_trigger: lt, right_trigger: rt,
                                    thumb_lx: lx, thumb_ly: ly, thumb_rx: rx, thumb_ry: ry,
                                };
                                last_pad_input = Instant::now();
                                if gamepad.is_none() && report != XUsbReport::default()
                                    && last_attempt.is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
                                {
                                    last_attempt = Some(Instant::now());
                                    match tokio::task::spawn_blocking(VirtualGamepadBridge::connect).await {
                                        Ok(Ok(bridge)) => gamepad = Some(bridge),
                                        result => {
                                            let detail = match result {
                                                Ok(Err(err)) => format!("{err:?}"),
                                                Err(err) => err.to_string(),
                                                Ok(Ok(_)) => unreachable!(),
                                            };
                                            warn!("Virtual gamepad unavailable: {detail}");
                                            let notice = lumadesk_proto::control::HostNoticeMsg {
                                                code: "ERR_GAMEPAD_UNAVAILABLE".into(),
                                                message: "电脑端虚拟手柄无法连接，请确认已安装的 ViGEmBus 可用".into(),
                                            };
                                            if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
                                                sess.arq_control.lock().unwrap().queue_message(&payload);
                                            }
                                        }
                                    }
                                }
                                if let Some(pad) = gamepad.as_mut() {
                                    if let Err(err) = pad.submit_state(report) {
                                        warn!("Virtual gamepad report failed: {err:?}");
                                        gamepad = None;
                                    }
                                }
                            }
                            flush_non_gamepad(&mut non_gamepad_batch, &mut injector, &mut last_uipi_notice);
                        }
                        Some(InputTaskCmd::ForceReleases { events }) => {
                            #[cfg(test)]
                            if let Some(probe) = &native_input_probe {
                                let _ = probe.send(events.into_iter().filter(InputEvent::is_release).collect());
                                continue;
                            }
                            let Some(sess) = session_ref.upgrade() else { break };
                            injector.set_display_rect(*sess.active_display_rect.lock().unwrap());
                            let releases: Vec<InputEvent> = events.into_iter().filter(InputEvent::is_release).collect();
                            if !releases.is_empty() {
                                injector.apply_events(&releases);
                            }
                        }
                        Some(InputTaskCmd::ReleaseAll) => {
                            release(&mut injector, &mut gamepad);
                        }
                        None => break,
                    },
                    _ = tick.tick() => {
                        if gamepad.is_none() && haptics == (0, 0) {
                            continue;
                        }
                        if last_pad_input.elapsed() > Duration::from_millis(750) || store.input_epoch_if_allowed().is_none() {
                            gamepad = None;
                        }
                        let next = match gamepad.as_mut() {
                            Some(pad) => pad.poll_haptics().map_or(haptics, |r| (r.left_motor, r.right_motor)),
                            None => (0, 0),
                        };
                        if next != haptics || (next != (0, 0) && last_rumble.elapsed() >= Duration::from_millis(100)) {
                            let Some(sess) = session_ref.upgrade() else { break };
                            let channel = UdpChannel::GamepadHaptics;
                            let feedback = lumadesk_proto::media::GamepadHapticsPacket {
                                left_motor: next.0,
                                right_motor: next.1,
                            };
                            if let Ok(packet) = seal_udp_packet(&sess.cipher, DIRECTION_S2C, sess.session_id,
                                channel, sess.tx_seq.next(channel), &feedback.encode()) {
                                let route = sess.route();
                                send_udp_or_turn(&socket, &relay, route.peer, route.via_turn, &packet).await;
                            }
                            haptics = next;
                            last_rumble = Instant::now();
                        }
                    }
                }
            }
            injector.release_all();
        });
        *session.input_worker.lock().unwrap() = Some(input_worker);
        Some(session)
    }

    /// Processes an encrypted UDP datagram belonging to the active session.
    /// Returns `true` if the client requested clean Disconnect.
    async fn handle_active_udp_packet(
        &self,
        sess: &Arc<ActiveSession>,
        datagram: &[u8],
        peer: SocketAddr,
        via_turn: bool,
        udp_socket: &Arc<DualUdpSocket>,
    ) -> bool {
        let Ok((hdr, pt)) = open_udp_packet(&sess.cipher, DIRECTION_C2S, datagram) else {
            return false;
        };

        let old_route = sess.route();
        let path_probe = hdr.channel == UdpChannel::UdpPing
            && !via_turn && pt.len() == 13 && pt.starts_with(DIRECT_PROBE_MAGIC);
        if !path_probe && via_turn != old_route.via_turn {
            return false;
        }

        // Per-channel RFC 6479 256-bit anti-replay check
        {
            let mut rws = sess.replay_windows.lock().unwrap();
            let rw = rws.entry(hdr.channel as u8).or_default();
            if !rw.check_and_accept(hdr.seq) {
                debug!(
                    "Dropped replayed UDP packet ch={:?} seq={}",
                    hdr.channel, hdr.seq
                );
                return false;
            }
        }

        if path_probe {
            let token = pt[5..].try_into().unwrap();
            let upgrade = sess.direct_upgrade.lock().unwrap().response(old_route.via_turn, peer, pt[4], token);
            if let Some(commit) = upgrade {
                if commit {
                    *sess.route.lock().unwrap() = SessionRoute { peer, via_turn: false };
                    sess.last_rx_unix_ms.store(now_ms(), Ordering::Relaxed);
                    self.store.update_telemetry(|t| {
                        t.client_addr = Some(peer.ip().to_string());
                        t.transport = Some(SessionTransport::Direct);
                    });
                    info!("TURN session {} upgraded to direct UDP at {peer}", sess.session_id);
                }
                self.reply_udp_ping(sess, udp_socket, peer, false, &pt).await;
            }
            return false;
        }

        sess.last_rx_unix_ms.store(now_ms(), Ordering::Relaxed);
        sess.input_idle_released.store(false, Ordering::Relaxed);
        {
            let mut route = sess.route.lock().unwrap();
            if route.peer != peer {
                info!("Client NAT rebinding detected: {} -> {}", route.peer, peer);
                route.peer = peer;
            }
        }

        match hdr.channel {
            UdpChannel::ReliableControl => {
                let Ok(arq) = ArqPacket::decode(&pt) else {
                    return false;
                };
                let (msgs, file_window_ready) = match arq.stream_id {
                    STREAM_CONTROL => (sess.arq_control.lock().unwrap().on_receive(arq), false),
                    STREAM_FILE => {
                        let mut file = sess.arq_file.lock().unwrap();
                        let msgs = file.on_receive(arq);
                        let ready = file.pending_count() == 0
                            && file.in_flight_count() < file.max_window;
                        (msgs, ready)
                    }
                    STREAM_TERMINAL => (sess.arq_terminal.lock().unwrap().on_receive(arq), false),
                    _ => (Vec::new(), false),
                };

                let mut disconnect = false;
                for raw in msgs {
                    if self.dispatch_control_msg(sess, &raw, udp_socket).await {
                        disconnect = true;
                        break;
                    }
                }
                if !disconnect && file_window_ready && self.store.settings().allow_file_transfer {
                    // Refill from the file worker now that the ACK freed room. The timer
                    // still checks for data when the worker has not produced the next chunk.
                    queue_download_message(sess);
                }
                flush_active_arq(sess, udp_socket, &self.turn_mgr).await;
                return disconnect;
            }
            UdpChannel::Input => {
                if let Some(epoch) = self.store.input_epoch_if_allowed() {
                    if let Ok(events) = decode_input_batch(&pt) {
                        let _ = sess.input_tx.try_send(InputTaskCmd::Events { epoch, events });
                    }
                }
            }
            UdpChannel::NackBitmap => {
                if let Ok(nack) = NackBitmapPacket::decode(&pt) {
                    let (missing, lost_timestamp) = {
                        let cache = sess.recent_shards.lock().unwrap();
                        (cache.find_missing(&nack), cache.evicted_timestamp_for(nack.frame_id))
                    };
                    if let Some(timestamp) = lost_timestamp {
                        sess.recovery.lock().unwrap().record(timestamp);
                    }
                    {
                        for shard in missing {
                            let seq = sess.tx_seq.next(UdpChannel::Video);
                            if let Ok(sealed) = seal_udp_packet(
                                &sess.cipher,
                                DIRECTION_S2C,
                                sess.session_id,
                                UdpChannel::Video,
                                seq,
                                &shard.encode(),
                            ) {
                                send_udp_or_turn(udp_socket, &self.turn_mgr, peer, via_turn, &sealed).await;
                            }
                        }
                    }
                }
            }
            UdpChannel::KeyframeReq => {
                sess.keyframe_requested.store(true, Ordering::Relaxed);
            }
            UdpChannel::Audio => self.handle_microphone_packet(sess, 0, &pt),
            UdpChannel::Microphone => {
                if let Some((generation, audio)) = pt.split_at_checked(4) {
                    let generation = u32::from_le_bytes(generation.try_into().unwrap());
                    if generation != 0 {
                        self.handle_microphone_packet(sess, generation, audio);
                    }
                }
            }
            UdpChannel::UdpPing => self.reply_udp_ping(sess, udp_socket, peer, via_turn, &pt).await,
            _ => {}
        }

        false
    }

    async fn reply_udp_ping(
        &self, sess: &ActiveSession, socket: &DualUdpSocket, peer: SocketAddr, via_turn: bool, payload: &[u8],
    ) {
        let channel = UdpChannel::UdpPong;
        let seq = sess.tx_seq.next(channel);
        if let Ok(pong) = seal_udp_packet(&sess.cipher, DIRECTION_S2C, sess.session_id, channel, seq, payload) {
            send_udp_or_turn(socket, &self.turn_mgr, peer, via_turn, &pong).await;
        }
    }

    fn handle_microphone_packet(&self, sess: &ActiveSession, generation: u32, bytes: &[u8]) {
        let settings = self.store.settings();
        if let Some(report) = sess.microphone.lock().unwrap().process_packet(&settings, generation, bytes) {
            send_mic_report(sess, report);
        }
    }

    async fn dispatch_control_msg(
        &self,
        sess: &Arc<ActiveSession>,
        raw: &[u8],
        udp_socket: &Arc<DualUdpSocket>,
    ) -> bool {
        let Ok((mtype, mbody)) = decode_control_payload(raw) else {
            return false;
        };
        #[cfg(test)]
        if self.native_controller_fixture.is_some()
            && !matches!(
                mtype,
                ControlMsgType::StartStream
                    | ControlMsgType::Ping
                    | ControlMsgType::ReliableInput
                    | ControlMsgType::Disconnect
            )
        {
            return false;
        }
        match mtype {
            ControlMsgType::WindowListReq => {
                let sess = sess.clone();
                tokio::task::spawn_blocking(move || {
                    if let Ok(windows) = lumadesk_capture::enumerate_capture_windows() {
                        if let Ok(payload) = encode_control_payload(
                            ControlMsgType::WindowListResp,
                            &lumadesk_proto::control::WindowListResp { windows },
                        ) {
                            sess.arq_control.lock().unwrap().queue_message(&payload);
                        }
                    }
                });
            }
            ControlMsgType::StartStream | ControlMsgType::SelectCaptureWindow => {
                let base_request = sess.last_stream_req.lock().unwrap().clone();
                let request = if mtype == ControlMsgType::SelectCaptureWindow {
                    serde_json::from_slice::<lumadesk_proto::control::SelectCaptureWindow>(mbody)
                        .ok()
                        .zip(base_request)
                        .and_then(|(selection, mut request)| {
                            if selection.hwnd.is_some_and(|hwnd| !lumadesk_capture::capture_window_exists(hwnd)) {
                                queue_window_notice(sess, "所选窗口已关闭或不可见，请刷新窗口列表");
                                return None;
                            }
                            request.capture_hwnd = selection.hwnd;
                            Some(request)
                        })
                } else {
                    serde_json::from_slice::<StartStreamRequest>(mbody).ok().map(|mut request| {
                        request.capture_hwnd = base_request
                            .filter(|req| req.display_index == request.display_index)
                            .and_then(|req| req.capture_hwnd);
                        request
                    })
                };
                if let Some(req) = request {
                    #[cfg(test)]
                    if let Some(fixture) = &self.native_controller_fixture {
                        fixture.send(self, sess, udp_socket, &req).await;
                        return false;
                    }
                    let selecting_window = mtype == ControlMsgType::SelectCaptureWindow;
                    *sess.last_stream_req.lock().unwrap() = Some(req.clone());
                    let gen = sess.stream_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    let sess_c = sess.clone();
                    let store_c = self.store.clone();
                    let udp_c = udp_socket.clone();
                    let turn_c = self.turn_mgr.clone();
                    let wan_info_c = self.verified_wan_info.clone();
                    let op_lock = sess.stream_op_lock.clone();
                    tokio::spawn(async move {
                        let _guard = op_lock.lock().await;
                        if sess_c.stream_gen.load(Ordering::Acquire) != gen {
                            return;
                        }
                        let prev = sess_c.stream_worker.lock().unwrap().take();
                        let sess_pipe = sess_c.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            if let Some(mut p) = prev {
                                p.stop();
                            }
                            start_stream_pipeline(req, store_c, sess_pipe, udp_c, turn_c, selecting_window)
                        })
                        .await;
                        match res {
                            Ok(Ok((started, mut worker, rect))) => {
                                if sess_c.stream_gen.load(Ordering::Acquire) != gen {
                                    let _ = tokio::task::spawn_blocking(move || worker.stop()).await;
                                    return;
                                }
                                *sess_c.active_display_rect.lock().unwrap() = rect;
                                *sess_c.stream_worker.lock().unwrap() = Some(worker);
                                let route = sess_c.route();
                                let peer_ip = route.peer.ip();
                                let is_external = route.via_turn
                                    || match peer_ip {
                                        std::net::IpAddr::V4(v4) => crate::stun::is_public_wan_ipv4(v4),
                                        std::net::IpAddr::V6(v6) => {
                                            !v6.is_loopback()
                                                && !v6.is_unicast_link_local()
                                                && (v6.segments()[0] & 0xfe00) != 0xfc00
                                        }
                                    };
                                if is_external {
                                    let label = if route.via_turn { "TURN 中继" } else { "外网直连" };
                                    *wan_info_c.lock().unwrap() =
                                        Some((label.to_string(), now_ms() / 1000));
                                }
                                if let Ok(p) =
                                    encode_control_payload(ControlMsgType::StreamStarted, &started)
                                {
                                    sess_c.arq_control.lock().unwrap().queue_message(&p);
                                }
                            }
                            Ok(Err(e)) => {
                                error!("start_stream_pipeline failed: {e:#}");
                                if selecting_window {
                                    queue_window_notice(&sess_c, "无法切换采集来源，请重试或恢复整个桌面");
                                } else {
                                    queue_stream_error(&sess_c, "无法开始视频串流，请检查电脑显示和编码设置");
                                }
                            }
                            Err(e) => {
                                error!("start_stream_pipeline task panicked: {e}");
                                queue_stream_error(&sess_c, "视频串流任务异常，请重试连接");
                            }
                        }
                    });
                }
            }
            ControlMsgType::UpdateStreamConfig => {
                if let Ok(upd) = serde_json::from_slice::<UpdateStreamConfig>(mbody) {
                    let needs_restart = upd.display_index.is_some()
                        || upd.width.is_some()
                        || upd.height.is_some()
                        || upd.codec.is_some()
                        || upd.hdr10.is_some()
                        || upd.yuv444.is_some();

                    if needs_restart {
                        let base_req = sess.last_stream_req.lock().unwrap().clone();
                        if let Some(mut new_req) = base_req {
                            if let Some(d) = upd.display_index {
                                new_req.display_index = d;
                                new_req.capture_hwnd = None;
                            }
                            if let Some(br) = upd.bitrate_kbps { new_req.bitrate_kbps = br; }
                            if let Some(f) = upd.fps { new_req.fps = f; }
                            if let Some(w) = upd.width { new_req.width = w; }
                            if let Some(h) = upd.height { new_req.height = h; }
                            if let Some(c) = upd.codec { new_req.codec = c; }
                            if let Some(hdr) = upd.hdr10 { new_req.hdr10 = Some(hdr); }
                            if let Some(y444) = upd.yuv444 { new_req.yuv444 = Some(y444); }
                            *sess.last_stream_req.lock().unwrap() = Some(new_req.clone());
                            let gen = sess.stream_gen.fetch_add(1, Ordering::AcqRel) + 1;
                            let sess_c = sess.clone();
                            let store_c = self.store.clone();
                            let udp_c = udp_socket.clone();
                            let turn_c = self.turn_mgr.clone();
                            let op_lock = sess.stream_op_lock.clone();
                            tokio::spawn(async move {
                                let _guard = op_lock.lock().await;
                                if sess_c.stream_gen.load(Ordering::Acquire) != gen {
                                    return;
                                }
                                let prev = sess_c.stream_worker.lock().unwrap().take();
                                let sess_pipe = sess_c.clone();
                                let res = tokio::task::spawn_blocking(move || {
                                    if let Some(mut p) = prev {
                                        p.stop();
                                    }
                                    start_stream_pipeline(new_req, store_c, sess_pipe, udp_c, turn_c, true)
                                })
                                .await;
                                match res {
                                    Ok(Ok((started, mut worker, rect))) => {
                                        if sess_c.stream_gen.load(Ordering::Acquire) != gen {
                                            let _ = tokio::task::spawn_blocking(move || worker.stop()).await;
                                            return;
                                        }
                                        *sess_c.active_display_rect.lock().unwrap() = rect;
                                        *sess_c.stream_worker.lock().unwrap() = Some(worker);
                                        if let Ok(p) = encode_control_payload(
                                            ControlMsgType::StreamStarted,
                                            &started,
                                        ) {
                                            sess_c.arq_control.lock().unwrap().queue_message(&p);
                                        }
                                    }
                                    Ok(Err(e)) => {
                                        error!("stream reconfigure restart failed: {e:#}");
                                        queue_stream_error(&sess_c, "无法应用新的串流设置，请调整画质后重试");
                                    }
                                    Err(e) => {
                                        error!("stream reconfigure task panicked: {e}");
                                        queue_stream_error(&sess_c, "调整串流设置时发生异常，请重试");
                                    }
                                }
                            });
                        }
                    } else if let Some(ref worker) = *sess.stream_worker.lock().unwrap() {
                        if let Some(br) = upd.bitrate_kbps {
                            worker.target_bitrate_kbps.store(br, Ordering::Relaxed);
                        }
                        if let Some(fps) = upd.fps {
                            worker
                                .target_fps
                                .store(fps.clamp(15, self.store.state().settings.max_fps.clamp(30, 144)), Ordering::Relaxed);
                        }
                        if let Some(req) = sess.last_stream_req.lock().unwrap().as_mut() {
                            if let Some(br) = upd.bitrate_kbps {
                                req.bitrate_kbps = br;
                            }
                            if let Some(fps) = upd.fps {
                                req.fps = fps;
                            }
                        }
                    }
                }
            }
            ControlMsgType::RequestKeyframe => {
                sess.keyframe_requested.store(true, Ordering::Relaxed);
            }
            ControlMsgType::ClipboardSync => {
                if self.store.state().settings.allow_clipboard {
                    if let Ok(clip) = serde_json::from_slice::<ClipboardSync>(mbody) {
                        *sess.last_remote_clip.lock().unwrap() = clip.text.clone();
                        let _ = set_clipboard_text(&clip.text);
                    }
                }
            }
            ControlMsgType::ImageClipboardSync => {
                if self.store.state().settings.allow_clipboard {
                    if let Ok(ic) = serde_json::from_slice::<ImageClipboardSync>(mbody) {
                        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&ic.png_b64) {
                            if raw.len() <= MAX_CLIPBOARD_IMAGE_BYTES {
                                let mut remote_hash = sess.last_remote_img_hash.lock().unwrap();
                                if set_clipboard_image_png(&raw).is_ok() {
                                    *remote_hash = get_clipboard_image_png(MAX_CLIPBOARD_IMAGE_BYTES)
                                        .map(|png| sha256_bytes(&png))
                                        .unwrap_or_default();
                                }
                            }
                        }
                    }
                }
            }
            ControlMsgType::StatsReport => {
                if let Ok(st) = serde_json::from_slice::<StatsReport>(mbody) {
                    *sess.network_feedback.lock().unwrap() = Some(NetworkFeedback {
                        received_at: Instant::now(),
                        loss_pct: st.loss_pct.clamp(0.0, 100.0),
                        delay_gradient_ms: st.delay_gradient_ms.clamp(-200.0, 400.0),
                    });
                    self.store.update_telemetry(|t| {
                        t.rtt_ms = st.rtt_ms;
                        t.loss_pct = st.loss_pct;
                        t.jitter_ms = st.jitter_ms;
                    });
                }
            }
            ControlMsgType::GameModeImeSwitch => {
                if self.store.state().settings.auto_en_ime_in_game {
                    switch_foreground_ime_english();
                }
            }
            ControlMsgType::Ping => {
                if let Ok(mut pp) = serde_json::from_slice::<PingPong>(mbody) {
                    pp.server_ts_us = now_us();
                    if let Ok(p) = encode_control_payload(ControlMsgType::Pong, &pp) {
                        sess.arq_control.lock().unwrap().queue_message(&p);
                    }
                }
            }
            ControlMsgType::ReliableInput => {
                // Support both JSON Vec<InputEvent> and compact binary decode_input_batch payloads.
                let parsed = if mbody.first() == Some(&b'[') {
                    serde_json::from_slice::<Vec<InputEvent>>(mbody).ok()
                } else {
                    decode_input_batch(mbody).ok().or_else(|| serde_json::from_slice::<Vec<InputEvent>>(mbody).ok())
                };
                if let Some(events) = parsed {
                    if let Some(epoch) = self.store.input_epoch_if_allowed() {
                        let _ = sess.input_tx.try_send(InputTaskCmd::Events { epoch, events });
                    } else {
                        // Even in view-only mode, allow release events so no held key/button can stick.
                        let releases: Vec<InputEvent> = events.into_iter().filter(InputEvent::is_release).collect();
                        if !releases.is_empty() {
                            let _ = sess.input_tx.try_send(InputTaskCmd::ForceReleases { events: releases });
                        }
                    }
                }
            }
            ControlMsgType::LockScreen => {
                if !self.store.state().settings.allow_input_control {
                    queue_control_disabled(sess);
                } else {
                    info!("Client '{}' requested workstation lock", sess.client_name);
                    let _ = lock_workstation();
                }
            }
            ControlMsgType::ThumbnailRequest => {
                if sess.last_stream_req.lock().unwrap().as_ref().is_some_and(|req| req.capture_hwnd.is_some()) {
                    return false;
                }
                // Serve recent 2-second cache immediately; otherwise capture off the UDP loop via spawn_blocking.
                if let Some((at, cached)) = sess.thumbnail_cache.lock().unwrap().as_ref() {
                    if at.elapsed() < Duration::from_secs(2) {
                        if let Ok(p) = encode_control_payload(ControlMsgType::ThumbnailResponse, cached) {
                            sess.arq_control.lock().unwrap().queue_message(&p);
                        }
                        return false;
                    }
                }
                if !sess.thumbnail_inflight.swap(true, Ordering::AcqRel) {
                    let sess_c = sess.clone();
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(|| capture_desktop_thumbnail_jpeg(480, 270, 72)).await;
                        sess_c.thumbnail_inflight.store(false, Ordering::Release);
                        if let Ok(Ok((jpeg, w, h))) = res {
                            let resp = ThumbnailResponse {
                                jpeg_b64: base64::engine::general_purpose::STANDARD.encode(jpeg),
                                width: w,
                                height: h,
                                hwnd: None,
                            };
                            *sess_c.thumbnail_cache.lock().unwrap() = Some((Instant::now(), resp.clone()));
                            if let Ok(p) = encode_control_payload(ControlMsgType::ThumbnailResponse, &resp) {
                                sess_c.arq_control.lock().unwrap().queue_message(&p);
                            }
                        }
                    });
                }
            }
            ControlMsgType::PowerAction => {
                if !self.store.state().settings.allow_input_control {
                    queue_control_disabled(sess);
                } else if let Ok(pa) = serde_json::from_slice::<PowerActionMsg>(mbody) {
                    self.store.record_audit("power_action", &sess.client_id, &pa.action);
                    match pa.action.as_str() {
                        "lock" => {
                            let _ = lock_workstation();
                        }
                        "restart" => {
                            let _ = std::process::Command::new("shutdown")
                                .args(["/r", "/t", "3"])
                                .spawn();
                        }
                        "shutdown" => {
                            let _ = std::process::Command::new("shutdown")
                                .args(["/s", "/t", "3"])
                                .spawn();
                        }
                        _ => {}
                    }
                }
            }
            ControlMsgType::PrivacyModeUpdate => {
                if !self.store.state().settings.allow_input_control {
                    queue_control_disabled(sess);
                } else if let Ok(pm) = serde_json::from_slice::<PrivacyModeMsg>(mbody) {
                    let mut st = self.store.state().settings;
                    st.privacy_mode = pm.mode.clone();
                    self.store.update_settings(st);
                    apply_privacy_mode(&pm.mode);
                }
                queue_host_state(sess, &self.store);
            }
            ControlMsgType::AudioControlUpdate => {
                if !self.store.settings().allow_input_control {
                    queue_control_disabled(sess);
                } else if let Ok(ac) = serde_json::from_slice::<AudioControlMsg>(mbody) {
                    let mut st = self.store.state().settings;
                    if let Some(stream_audio) = ac.stream_audio {
                        st.audio_enabled = stream_audio;
                    }
                    if let Some(mute_host) = ac.mute_host {
                        st.host_mute_enabled = mute_host;
                        if mute_host {
                            if let Err(e) = lumadesk_audio::mute::enable_host_mute() {
                                warn!("Host mute enable failed: {e}");
                                lumadesk_audio::mute::restore_original_audio_endpoint();
                                st.host_mute_enabled = false;
                                queue_host_mute_failure(sess, e.to_string());
                            }
                        } else {
                            lumadesk_audio::mute::restore_original_audio_endpoint();
                        }
                    }
                    self.store.update_settings(st);
                }
                queue_host_state(sess, &self.store);
            }
            ControlMsgType::SendCtrlAltDel => {
                if !self.store.state().settings.allow_input_control {
                    queue_control_disabled(sess);
                } else if !send_sas_via_service_pipe() {
                    let notice = lumadesk_proto::control::HostNoticeMsg {
                        code: "ERR_NO_SVC".to_string(),
                        message: "发送 Ctrl+Alt+Del 需要安装 Strata 系统服务（lumadesk-svc --install）".to_string(),
                    };
                    if let Ok(p) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
                        sess.arq_control.lock().unwrap().queue_message(&p);
                    }
                }
            }
            ControlMsgType::FileListReq => {
                if let Ok(req) = serde_json::from_slice::<FileListReq>(mbody) {
                    let allow = self.store.state().settings.allow_file_transfer;
                    let sess_c = sess.clone();
                    tokio::spawn(async move {
                        let resp = if allow {
                            let req_path = req.path.clone();
                            tokio::task::spawn_blocking(move || list_directory(&req_path))
                                .await
                                .unwrap_or_else(|_| lumadesk_proto::control::FileListResp {
                                    path: req.path,
                                    entries: Vec::new(),
                                    error: Some("读取目录失败".into()),
                                })
                        } else {
                            lumadesk_proto::control::FileListResp {
                                path: req.path,
                                entries: Vec::new(),
                                error: Some("电脑端未开启文件传输".into()),
                            }
                        };
                        if let Ok(p) = encode_control_payload(ControlMsgType::FileListResp, &resp) {
                            sess_c.arq_file.lock().unwrap().queue_message(&p);
                        }
                    });
                }
            }
            ControlMsgType::FileDownloadReq => {
                if let Ok(req) = serde_json::from_slice::<FileDownloadReq>(mbody) {
                    let mut download = sess.file_download.lock().unwrap();
                    if !self.store.state().settings.allow_file_transfer {
                        queue_file_complete(sess, file_failure(req.transfer_id, "电脑端未开启文件传输".into()));
                    } else if download.is_some() {
                        queue_file_complete(sess, file_failure(req.transfer_id, "已有下载任务进行中".into()));
                    } else {
                        *download = Some(ActiveDownload::start(req));
                    }
                }
            }
            ControlMsgType::FileUploadInit => {
                if let Ok(init) = serde_json::from_slice::<FileUploadInit>(mbody) {
                    let settings = self.store.state().settings;
                    if !settings.allow_file_transfer {
                        queue_file_complete(sess, file_failure(init.transfer_id, "电脑端未开启文件传输".into()));
                    } else if let Err(e) = sess.file_manager.lock().unwrap().init_upload(&init, &settings.file_save_dir) {
                        queue_file_complete(sess, file_failure(init.transfer_id, format!("无法开始上传: {e}")));
                    }
                }
            }
            ControlMsgType::FileChunk => {
                if let Ok(chunk) = serde_json::from_slice::<FileChunkMsg>(mbody) {
                    let mut manager = sess.file_manager.lock().unwrap();
                    if manager.has_upload(&chunk.transfer_id) {
                        let result = if self.store.state().settings.allow_file_transfer {
                            manager.write_upload_chunk(&chunk)
                        } else {
                            Err(anyhow!("电脑端已关闭文件传输"))
                        };
                        if let Err(e) = result {
                            manager.cancel_upload(&chunk.transfer_id);
                            queue_file_complete(sess, file_failure(chunk.transfer_id, format!("上传中断: {e}")));
                        }
                    }
                }
            }
            ControlMsgType::FileComplete => {
                if let Ok(done) = serde_json::from_slice::<FileCompleteMsg>(mbody) {
                    if !done.ok {
                        let mut download = sess.file_download.lock().unwrap();
                        if download.as_ref().is_some_and(|job| job.transfer_id == done.transfer_id) {
                            *download = None;
                        }
                    }
                    let mut manager = sess.file_manager.lock().unwrap();
                    if manager.has_upload(&done.transfer_id) {
                        let res = if self.store.state().settings.allow_file_transfer {
                            manager.finalize_upload(&done)
                        } else {
                            manager.cancel_upload(&done.transfer_id);
                            file_failure(done.transfer_id, "电脑端已关闭文件传输".into())
                        };
                        queue_file_complete(sess, res);
                    }
                }
            }
            ControlMsgType::TerminalOpen => {
                if let Ok(request) = serde_json::from_slice::<TerminalOpenMsg>(mbody) {
                    self.open_terminal(sess, request);
                }
            }
            ControlMsgType::TerminalResize => {
                if let Ok(request) = serde_json::from_slice::<TerminalResizeMsg>(mbody) {
                    self.submit_terminal(sess, request.term_id, TerminalCommand::Resize(request.cols, request.rows));
                }
            }
            ControlMsgType::TerminalData => {
                if let Ok(request) = serde_json::from_slice::<TerminalDataMsg>(mbody) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(request.data_b64) {
                        if bytes.len() <= 64 * 1024 {
                            self.submit_terminal(sess, request.term_id, TerminalCommand::Write(bytes));
                        }
                    }
                }
            }
            ControlMsgType::TerminalClose => {
                #[derive(serde::Deserialize)]
                struct CloseRequest { term_id: u32 }
                if let Ok(request) = serde_json::from_slice::<CloseRequest>(mbody) {
                    let worker = sess.terminals.lock().unwrap().remove(&request.term_id);
                    if let Some(worker) = worker {
                        sess.closing_terminals.lock().unwrap().push(worker.completion.clone());
                        drop(worker);
                        queue_terminal_status(sess, request.term_id, TerminalStatusKind::Closed, None);
                    }
                }
            }

            ControlMsgType::AppListReq => {
                let sess_c = sess.clone();
                tokio::spawn(async move {
                    if let Ok(apps) = tokio::task::spawn_blocking(crate::apps::enumerate_quick_launch_apps).await {
                        let resp = lumadesk_proto::control::AppListResp { apps };
                        if let Ok(p) = encode_control_payload(ControlMsgType::AppListResp, &resp) {
                            sess_c.arq_control.lock().unwrap().queue_message(&p);
                        }
                    }
                });
            }
            ControlMsgType::LaunchAppReq => {
                if !self.store.settings().allow_input_control {
                    queue_control_disabled(sess);
                } else if let Ok(req) = serde_json::from_slice::<lumadesk_proto::control::LaunchAppReq>(mbody) {
                    let sess_c = sess.clone();
                    let client_name = sess.client_name.clone();
                    tokio::spawn(async move {
                        let app_id = req.id.clone();
                        match tokio::task::spawn_blocking(move || crate::apps::launch_quick_app_by_id(&app_id)).await {
                            Ok(Ok(launched_path)) => {
                                info!("Client '{}' quick-launched app id='{}' ({})", client_name, req.id, launched_path);
                            }
                            Ok(Err(e)) => {
                                warn!("LaunchAppReq rejected for id='{}': {e}", req.id);
                                let notice = lumadesk_proto::control::HostNoticeMsg {
                                    code: "ERR_LAUNCH_APP".into(),
                                    message: format!("无法启动应用：{e}"),
                                };
                                if let Ok(p) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
                                    sess_c.arq_control.lock().unwrap().queue_message(&p);
                                }
                            }
                            Err(e) => {
                                warn!("LaunchAppReq task failed: {e}");
                            }
                        }
                    });
                }
            }
            ControlMsgType::MicUplinkStop => {
                if let Ok(stop) = serde_json::from_slice::<MicUplinkStop>(mbody) {
                    if stop.generation != 0 {
                        sess.microphone.lock().unwrap().stop_generation(stop.generation);
                    }
                }
            }
            ControlMsgType::Disconnect => {
                info!("Client '{}' sent Disconnect", sess.client_name);
                return true;
            }
            _ => debug!("Control message {:?} acknowledged", mtype),
        }
        false
    }

    fn open_terminal(&self, sess: &Arc<ActiveSession>, request: TerminalOpenMsg) {
        let id = request.term_id;
        self.reap_terminals(sess);
        let Some(epoch) = self.store.terminal_epoch_if_allowed() else {
            queue_terminal_status(sess, id, TerminalStatusKind::Rejected, Some("电脑端未允许远程终端"));
            return;
        };
        let mut terminals = sess.terminals.lock().unwrap();
        if terminals.contains_key(&id) {
            return;
        }
        let Ok(permit) = self.terminal_slots.clone().try_acquire_owned() else {
            queue_terminal_status(sess, id, TerminalStatusKind::Rejected, Some("电脑端终端仍在使用或关闭，请稍后重试"));
            return;
        };
        let session = Arc::downgrade(sess);
        let store = self.store.clone();
        let allowed = move || store.terminal_epoch_if_allowed() == Some(epoch);
        let worker = TerminalWorker::start(request, epoch, permit, allowed, move |event| {
            let Some(session) = session.upgrade() else { return };
            match event {
                TerminalEvent::Ready => queue_terminal_status(&session, id, TerminalStatusKind::Ready, None),
                TerminalEvent::Failed => queue_terminal_status(&session, id, TerminalStatusKind::Rejected, Some("电脑端终端启动失败")),
                TerminalEvent::Closed => queue_terminal_status(&session, id, TerminalStatusKind::Closed, Some("电脑端终端进程已退出")),
                TerminalEvent::Output(bytes) => {
                    let mut stream = session.arq_terminal.lock().unwrap();
                    if stream.pending_count() < 64 {
                        let data = TerminalDataMsg {
                            term_id: id,
                            data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                        };
                        if let Ok(frame) = encode_control_payload(ControlMsgType::TerminalData, &data) {
                            stream.queue_message(&frame);
                        }
                    }
                }
            }
        });
        match worker {
            Ok(worker) => { terminals.insert(id, worker); }
            Err(error) => {
                warn!("Could not start remote terminal worker: {error}");
                queue_terminal_status(sess, id, TerminalStatusKind::Rejected, Some("电脑端终端启动失败"));
            }
        }
    }

    fn submit_terminal(&self, sess: &ActiveSession, id: u32, command: TerminalCommand) {
        let epoch = self.store.terminal_epoch_if_allowed();
        if let Some(worker) = sess.terminals.lock().unwrap().get(&id) {
            if Some(worker.epoch) == epoch && !worker.submit(command) {
                queue_terminal_status(sess, id, TerminalStatusKind::Busy, Some("终端正在处理输入，请稍后重试"));
            }
        }
    }

    fn reap_terminals(&self, sess: &ActiveSession) {
        let epoch = self.store.terminal_epoch_if_allowed();
        let mut closing = sess.closing_terminals.lock().unwrap();
        closing.retain(|completion| completion.has_changed().is_ok());
        sess.terminals.lock().unwrap().retain(|id, worker| {
            if Some(worker.epoch) != epoch {
                closing.push(worker.completion.clone());
                queue_terminal_status(sess, *id, TerminalStatusKind::Closed, Some("电脑端已撤回远程终端权限"));
                false
            } else {
                worker.completion.has_changed().is_ok()
            }
        });
    }

    async fn teardown_session(
        &self,
        sess: Arc<ActiveSession>,
        udp_socket: &DualUdpSocket,
        notify_client: bool,
    ) -> SessionCleanup {
        let input_worker = sess.input_worker.lock().unwrap().take();
        if let Some(worker) = input_worker {
            worker.abort();
            let _ = worker.await;
        }
        if notify_client {
            if let Ok(p) =
                encode_control_payload(ControlMsgType::Disconnect, &serde_json::json!({}))
            {
                sess.arq_control.lock().unwrap().queue_message(&p);
                flush_active_arq(&sess, udp_socket, &self.turn_mgr).await;
            }
        }
        sess.clip_stop.store(true, Ordering::Relaxed);
        *sess.file_manager.lock().unwrap() = FileTransferManager::new();
        drop(sess.file_download.lock().unwrap().take());
        let mut closing_terminals = std::mem::take(&mut *sess.closing_terminals.lock().unwrap());
        for (_, term) in sess.terminals.lock().unwrap().drain() {
            closing_terminals.push(term.completion.clone());
            drop(term);
        }
        sess.stream_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(mut worker) = sess.stream_worker.lock().unwrap().take() {
            worker.stop();
        }
        sess.microphone.lock().unwrap().renderer.take();
        // Always clear privacy curtain, restore physical audio & mic, and allow display sleep on disconnect
        disable_privacy_curtain();
        let output_restored = lumadesk_audio::mute::restore_original_audio_endpoint();
        let mic_restored = lumadesk_audio::mute::restore_original_mic_endpoint();
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        self.store.update_telemetry(|t| *t = Default::default());
        self.store.record_audit(
            "session_ended",
            &sess.client_id,
            format!("session={}", sess.session_id),
        );
        if self.store.state().settings.lock_on_disconnect {
            info!("Locking workstation on disconnect as configured");
            let _ = lock_workstation();
        }
        SessionCleanup { closing_terminals, audio_restored: output_restored && mic_restored }
    }

    fn host_capabilities(&self, settings: &crate::state::HostSettings) -> HostCapabilities {
        let nv_caps = lumadesk_encode::nvenc_native::probe_native_nvenc_capabilities();
        let mic_probe = probe_virtual_mic_status_with_fallback(
            Some(&settings.mic_target_device_id),
            settings.mic_direct_speaker_fallback,
        );
        HostCapabilities {
            codecs: vec!["hevc".to_string(), "h264".to_string()],
            audio_codecs: vec!["opus".to_string(), "pcm".to_string(), "adpcm".to_string()],
            max_fps: settings.max_fps,
            gpu_name: self.gpu_name.clone(),
            supports_nvenc_zero_copy: nv_caps.is_available(),
            supports_hdr10: nv_caps.supports_hdr10(),
            supports_yuv444: nv_caps.supports_yuv444(),
            supports_hardware_cursor: true,
            supports_window_capture: lumadesk_capture::supports_window_capture(),
            virtual_mic_ready: settings.mic_passthrough && mic_probe.ready,
            virtual_mic_name: mic_probe
                .capture_device_name
                .or(mic_probe.render_device_name),
        }
    }
}

async fn recv_host_packet(
    sock: &DualUdpSocket,
    buf4: &mut [u8],
    buf6: &mut [u8],
    frames: &mut mpsc::Receiver<(SocketAddr, Vec<u8>)>,
) -> std::io::Result<(usize, SocketAddr, bool, Option<Vec<u8>>)> {
    tokio::select! {
        udp = recv_dual_udp(sock, buf4, buf6) => udp.map(|(n, peer, v6)| (n, peer, v6, None)),
        Some((peer, data)) = frames.recv() => Ok((data.len(), peer, false, Some(data))),
    }
}

async fn recv_dual_udp(
    sock: &DualUdpSocket,
    buf4: &mut [u8],
    buf6: &mut [u8],
) -> std::io::Result<(usize, SocketAddr, bool)> {
    match sock.v6 {
        Some(ref v6) => {
            tokio::select! {
                r4 = sock.v4.recv_from(buf4) => r4.map(|(n, a)| (n, a, false)),
                r6 = v6.recv_from(buf6) => r6.map(|(n, a)| (n, a, true)),
            }
        }
        None => sock.v4.recv_from(buf4).await.map(|(n, a)| (n, a, false)),
    }
}

async fn send_udp_or_turn(
    udp_socket: &DualUdpSocket,
    turn_mgr: &TurnRelayManager,
    peer: SocketAddr,
    via_turn: bool,
    payload: &[u8],
) {
    if let Some((destination, packet)) = peer_datagram(turn_mgr, peer, via_turn, payload) {
        if via_turn {
            let _ = turn_mgr.send_relay_packet(udp_socket, destination, &packet, is_video_datagram(payload)).await;
        } else {
            let _ = send_normalized(udp_socket, destination, &packet).await;
        }
    }
}

fn is_video_datagram(payload: &[u8]) -> bool {
    UdpEnvelopeHeader::from_bytes(payload).is_ok_and(|header| header.channel == UdpChannel::Video)
}

fn peer_datagram<'a>(
    turn_mgr: &TurnRelayManager,
    peer: SocketAddr,
    via_turn: bool,
    payload: &'a [u8],
) -> Option<(SocketAddr, std::borrow::Cow<'a, [u8]>)> {
    if via_turn {
        turn_mgr.wrap_outbound_if_relayed(peer, payload)
            .map(|(destination, packet)| (destination, std::borrow::Cow::Owned(packet)))
    } else {
        Some((peer, std::borrow::Cow::Borrowed(payload)))
    }
}

async fn flush_pending_arq(
    pend: &mut PendingSession,
    udp_socket: &DualUdpSocket,
    turn_mgr: &TurnRelayManager,
) {
    let pkts = pend.arq_control.poll_transmit(Instant::now());
    for pkt in pkts {
        let seq = pend.tx_seq.next(UdpChannel::ReliableControl);
        if let Ok(sealed) = seal_udp_packet(
            &pend.cipher,
            DIRECTION_S2C,
            pend.session_id,
            UdpChannel::ReliableControl,
            seq,
            &pkt.encode(),
        ) {
            send_udp_or_turn(udp_socket, turn_mgr, pend.peer, pend.via_turn, &sealed).await;
        }
    }
}

fn queue_file_complete(sess: &ActiveSession, done: FileCompleteMsg) {
    if let Ok(payload) = encode_control_payload(ControlMsgType::FileComplete, &done) {
        sess.arq_file.lock().unwrap().queue_message(&payload);
    }
}

fn queue_window_notice(sess: &ActiveSession, message: &str) {
    let notice = lumadesk_proto::control::HostNoticeMsg {
        code: "window_capture".into(),
        message: message.into(),
    };
    if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
        sess.arq_control.lock().unwrap().queue_message(&payload);
    }
}

fn queue_stream_error(sess: &ActiveSession, message: &str) {
    let notice = lumadesk_proto::control::HostNoticeMsg {
        code: "ERR_STREAM".into(),
        message: message.into(),
    };
    if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
        sess.arq_control.lock().unwrap().queue_message(&payload);
    }
}

fn queue_terminal_status(sess: &ActiveSession, term_id: u32, state: TerminalStatusKind, message: Option<&str>) {
    let status = TerminalStatusMsg { term_id, state, message: message.map(str::to_owned) };
    if let Ok(frame) = encode_control_payload(ControlMsgType::TerminalStatus, &status) {
        sess.arq_control.lock().unwrap().queue_message(&frame);
    }
}

fn build_host_state_sync_from_store(store: &HostStateStore) -> HostStateSync {
    let settings = store.settings();
    let mic = probe_virtual_mic_status_with_fallback(
        Some(&settings.mic_target_device_id),
        settings.mic_direct_speaker_fallback,
    );
    HostStateSync {
        privacy_mode: settings.privacy_mode,
        host_mute_enabled: settings.host_mute_enabled,
        audio_enabled: settings.audio_enabled,
        allow_input_control: settings.allow_input_control,
        mic_passthrough: settings.mic_passthrough,
        virtual_mic_ready: settings.mic_passthrough && mic.ready,
        virtual_mic_name: mic.capture_device_name.or(mic.render_device_name),
        file_save_dir: settings.file_save_dir,
    }
}

fn queue_host_state(sess: &ActiveSession, store: &HostStateStore) {
    if !sess.supports_host_state_sync {
        return;
    }
    let state = build_host_state_sync_from_store(store);
    if let Ok(payload) = encode_control_payload(ControlMsgType::HostStateSync, &state) {
        sess.arq_control.lock().unwrap().queue_message(&payload);
    }
}

fn queue_host_mute_failure(sess: &ActiveSession, message: String) {
    let notice = lumadesk_proto::control::HostNoticeMsg {
        code: "host_mute_failed".into(),
        message,
    };
    if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
        sess.arq_control.lock().unwrap().queue_message(&payload);
    }
}

fn queue_control_disabled(sess: &ActiveSession) {
    let notice = lumadesk_proto::control::HostNoticeMsg {
        code: "ERR_CONTROL_DISABLED".into(),
        message: "电脑端已禁止远程控制操作（当前为仅观看模式）".into(),
    };
    if let Ok(payload) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
        sess.arq_control.lock().unwrap().queue_message(&payload);
    }
}

fn cancel_download(sess: &ActiveSession) {
    if let Some(job) = sess.file_download.lock().unwrap().take() {
        queue_file_complete(sess, file_failure(job.transfer_id, "电脑端已关闭文件传输".into()));
    }
}

fn queue_download_message(sess: &ActiveSession) {
    let mut download = sess.file_download.lock().unwrap();
    if let Some(job) = download.as_mut() {
        let mut arq = sess.arq_file.lock().unwrap();
        if arq.pending_count() == 0 {
            match job.next_message() {
                Ok(Some(payload)) => arq.queue_message(&payload),
                Ok(None) => {}
                Err(_) => *download = None,
            }
        }
    }
}

async fn flush_active_arq(
    sess: &ActiveSession,
    udp_socket: &DualUdpSocket,
    turn_mgr: &TurnRelayManager,
) {
    let now = Instant::now();
    let route = sess.route();
    let mut to_send = Vec::new();
    to_send.extend(sess.arq_control.lock().unwrap().poll_transmit(now));
    to_send.extend(sess.arq_terminal.lock().unwrap().poll_transmit(now));

    // Module A2: Yield bulk file transfer window & per-tick burst to video/audio/control
    // whenever live video streaming, packet loss/jitter, or TURN relay is active.
    let streaming_active = sess.stream_worker.lock().unwrap().is_some();
    let recent_fb = (*sess.network_feedback.lock().unwrap())
        .filter(|sample| sample.received_at.elapsed() < Duration::from_secs(3));
    let (file_window, file_burst) = if route.via_turn
        || recent_fb.is_some_and(|fb| fb.loss_pct >= 2.0 || fb.delay_gradient_ms >= 20.0)
    {
        (4usize, 4usize)
    } else if streaming_active || recent_fb.is_some_and(|fb| fb.loss_pct >= 0.5) {
        (12usize, 8usize)
    } else {
        (32usize, 32usize)
    };
    {
        let mut file_arq = sess.arq_file.lock().unwrap();
        file_arq.set_max_window(file_window);
        to_send.extend(file_arq.poll_transmit_budget(now, file_burst));
    }

    for pkt in to_send {
        let seq = sess.tx_seq.next(UdpChannel::ReliableControl);
        if let Ok(sealed) = seal_udp_packet(
            &sess.cipher,
            DIRECTION_S2C,
            sess.session_id,
            UdpChannel::ReliableControl,
            seq,
            &pkt.encode(),
        ) {
            send_udp_or_turn(udp_socket, turn_mgr, route.peer, route.via_turn, &sealed).await;
        }
    }
}

struct StreamPipelineHandle {
    stop_flag: Arc<AtomicBool>,
    target_bitrate_kbps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    pacer_thread: Option<std::thread::JoinHandle<()>>,
    audio_capturer: Option<AudioCapturer>,
    applied_stream_settings: bool,
}

impl StreamPipelineHandle {
    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(mut a) = self.audio_capturer.take() {
            a.stop();
        }
        if let Some(h) = self.video_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.pacer_thread.take() {
            let _ = h.join();
        }
        if std::mem::take(&mut self.applied_stream_settings) {
            disable_privacy_curtain();
            lumadesk_audio::mute::restore_original_audio_endpoint();
        }
    }
}

impl Drop for StreamPipelineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct VideoInitMeta {
    width: u32,
    height: u32,
    native_width: u32,
    native_height: u32,
    rect: lumadesk_capture::RECT,
    encoder_name: String,
    codec: String,
    hdr10: bool,
    yuv444: bool,
    full_range: bool,
}

/// Fit the full desktop inside the stream bounds without changing the monitor or input mapping.
pub fn fit_stream_resolution(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> Result<(u32, u32)> {
    let w = if max_w == 0 { src_w } else { max_w.min(src_w) };
    let h = if max_h == 0 { src_h } else { max_h.min(src_h) };
    if w == 0 || h == 0 {
        return Err(anyhow!("display has no usable resolution"));
    }

    let (w, h) = if u64::from(w) * u64::from(src_h) <= u64::from(h) * u64::from(src_w) {
        (w, (u64::from(w) * u64::from(src_h) / u64::from(src_w)) as u32)
    } else {
        ((u64::from(h) * u64::from(src_w) / u64::from(src_h)) as u32, h)
    };
    let (w, h) = (w & !1, h & !1);
    if w < 320 || h < 240 {
        return Err(anyhow!("stream resolution {w}x{h} is below the encoder minimum"));
    }
    Ok((w, h))
}

fn scale_bgra(src: &[u8], src_size: (usize, usize), dst: &mut Vec<u8>, dst_size: (usize, usize)) {
    let (src_w, src_h) = src_size;
    let (dst_w, dst_h) = dst_size;
    dst.resize(dst_w * dst_h * 4, 0);
    for y in 0..dst_h {
        let row = (y * src_h / dst_h) * src_w;
        for x in 0..dst_w {
            let from = (row + x * src_w / dst_w) * 4;
            let to = (y * dst_w + x) * 4;
            dst[to..to + 4].copy_from_slice(&src[from..from + 4]);
        }
    }
}

fn resolve_stream_color(
    request: &StartStreamRequest,
    settings: &HostSettings,
    codec: VideoCodecId,
    supports_hdr10: bool,
    supports_yuv444: bool,
) -> (bool, bool) {
    if request.sdr_420_only {
        return (false, false);
    }
    let (requested_hdr, requested_yuv444) = match (request.hdr10, request.yuv444) {
        (None, None) => (settings.hdr_enabled, settings.true_color_444),
        (hdr, yuv444) => (hdr.unwrap_or_default(), yuv444.unwrap_or_default()),
    };
    let yuv444 = requested_yuv444 && supports_yuv444;
    let hdr10 = requested_hdr
        && !yuv444
        && codec == VideoCodecId::Hevc
        && supports_hdr10;
    (hdr10, yuv444)
}

fn media_transport(sess: &ActiveSession, turn_mgr: &TurnRelayManager) -> MediaTransport {
    if !sess.route().via_turn {
        MediaTransport::DirectUdp
    } else if sess.peer_relay_uses_stream
        || matches!(turn_mgr.active_transport(), Some("TURN-TLS443" | "TURN-TCP3478"))
    {
        MediaTransport::TurnStream
    } else {
        MediaTransport::TurnUdp
    }
}

fn queue_priority_media(
    sess: &ActiveSession, turn_mgr: &TurnRelayManager,
    udp_pacer: &std::sync::mpsc::SyncSender<Vec<u8>>, packet: Vec<u8>,
) {
    let route = sess.route();
    if route.via_turn {
        if let Some((destination, wrapped)) = turn_mgr.wrap_outbound_if_relayed(route.peer, &packet) {
            if turn_mgr.try_send_stream(destination, &wrapped, false).is_some() {
                return;
            }
        }
    }
    let _ = udp_pacer.try_send(packet);
}

fn start_stream_pipeline(
    req: StartStreamRequest,
    store: HostStateStore,
    sess: Arc<ActiveSession>,
    udp_socket: Arc<DualUdpSocket>,
    turn_mgr: TurnRelayManager,
    format_boundary: bool,
) -> Result<(StreamStartedResponse, StreamPipelineHandle, lumadesk_capture::RECT)> {
    let st_settings = store.state().settings;
    let displays = enumerate_displays()?;
    let target = displays
        .iter()
        .find(|d| d.info.index == req.display_index)
        .or_else(|| displays.first())
        .ok_or_else(|| anyhow!("no display available"))?
        .clone();

    fit_stream_resolution(target.info.width, target.info.height, req.width, req.height)?;
    let mut fps = req.fps.clamp(15, st_settings.max_fps.clamp(30, 144));
    let route = sess.route();
    let transport = media_transport(&sess, &turn_mgr);
    let requested_bitrate = req.bitrate_kbps.clamp(1500, 120_000);
    let bitrate_kbps = transport.startup_bitrate(requested_bitrate);
    if route.via_turn {
        fps = fps.min(60);
    }
    let codec_pref = if req.codec.is_empty() || req.codec.eq_ignore_ascii_case("auto") {
        st_settings.default_codec.as_str()
    } else {
        req.codec.as_str()
    };
    let codec_id =
        if codec_pref.eq_ignore_ascii_case("hevc") || codec_pref.eq_ignore_ascii_case("h265") {
            VideoCodecId::Hevc
        } else {
            VideoCodecId::H264
        };
    let fec_enabled = req.fec_enabled && store.state().settings.fec_enabled;
    let extra_flags = (if req.full_range_sdr {
        VIDEO_FLAG_FULL_RANGE
    } else {
        0
    }) | (if req.hdr10 == Some(true) { VIDEO_FLAG_HDR10 } else { 0 })
        | (if req.yuv444 == Some(true) { VIDEO_FLAG_YUV444 } else { 0 });

    *sess.recovery.lock().unwrap() = FrameRecovery::None;
    *sess.network_feedback.lock().unwrap() = None;
    let stop_flag = Arc::new(AtomicBool::new(false));
    let target_bitrate = Arc::new(AtomicU32::new(if transport == MediaTransport::TurnStream { requested_bitrate } else { bitrate_kbps }));
    let target_fps = Arc::new(AtomicU32::new(fps));
    let effective_bitrate = Arc::new(AtomicU32::new(bitrate_kbps));

    // Stage 1 (B4 Fix): Dedicated high-resolution OS sender thread replacing `tokio::time::sleep(160us)`.
    // Eliminates Windows 1..15.6ms async timer jitter on large IDR keyframes.
    let (single_tx, single_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(16);
    let (video_tx, video_rx) = std::sync::mpsc::sync_channel::<Vec<Vec<u8>>>(1);
    let queued_video = Arc::new(AtomicBool::new(false));
    let pacer_thread = {
        let sock = udp_socket.clone();
        let s_ref = sess.clone();
        let pacer_stop = stop_flag.clone();
        let pacer_turn = turn_mgr.clone();
        let pacer_br = effective_bitrate.clone();
        let queued = queued_video.clone();
        std::thread::Builder::new()
            .name("strata-udp-pacer".to_string())
            .spawn(move || {
                let send_now = |pkt: &[u8]| -> bool {
                    let route = s_ref.route();
                    let Some((destination, packet)) = peer_datagram(&pacer_turn, route.peer, route.via_turn, pkt) else { return false; };
                    if route.via_turn {
                        if let Some(result) = pacer_turn.try_send_stream(destination, &packet, is_video_datagram(pkt)) {
                            return result.is_ok();
                        }
                    }
                    if let Err(e) = try_send_normalized(&sock, destination, &packet) {
                        if e.kind() == std::io::ErrorKind::WouldBlock {
                            std::thread::yield_now();
                            let _ = try_send_normalized(&sock, destination, &packet);
                        }
                    }
                    true
                };
                let spin_wait_us = |us: u64| {
                    if us == 0 {
                        return;
                    }
                    let target = Instant::now() + Duration::from_micros(us);
                    while Instant::now() < target {
                        std::hint::spin_loop();
                    }
                };

                let burst_cap: f64 = 12_288.0;
                let mut bucket_bytes: f64 = burst_cap;
                let mut last_refill = Instant::now();

                while !pacer_stop.load(Ordering::Relaxed) {
                    if let Ok(pkt) = single_rx.try_recv() {
                        send_now(&pkt);
                    }
                    let batch = match video_rx.recv_timeout(Duration::from_millis(2)) {
                        Ok(batch) => batch,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    queued.store(false, Ordering::Release);
                    let transport = media_transport(&s_ref, &pacer_turn);
                    let rate_bps = transport.pacer_rate(pacer_br.load(Ordering::Relaxed));
                    for pkt in batch {
                        if pacer_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok(priority) = single_rx.try_recv() {
                            send_now(&priority);
                        }
                        let need = pkt.len() as f64;
                        loop {
                            let now = Instant::now();
                            let elapsed = now.duration_since(last_refill).as_secs_f64();
                            last_refill = now;
                            bucket_bytes = (bucket_bytes + elapsed * rate_bps).min(burst_cap);
                            if bucket_bytes >= need || pacer_stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let wait_us = ((need - bucket_bytes) / rate_bps * 1_000_000.0).ceil();
                            spin_wait_us((wait_us as u64).min(500));
                        }
                        if pacer_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        bucket_bytes -= need;
                        if !send_now(&pkt) {
                            break;
                        }
                    }
                }
            })?
    };
    let mut handle = StreamPipelineHandle {
        stop_flag: stop_flag.clone(),
        target_bitrate_kbps: target_bitrate.clone(),
        target_fps: target_fps.clone(),
        video_thread: None,
        pacer_thread: Some(pacer_thread),
        audio_capturer: None,
        applied_stream_settings: false,
    };

    // Stage 1 (B3 Fix): Default to pure-Rust 10ms Opus (~150B/pkt << 1200B MTU).
    // Even optional lossless PCM is split into two 5ms packets (960B + 52B = 1012B <= 1200B MTU)!
    let mut opus_encoder = if store.state().settings.audio_enabled
        && (req.audio_codec.is_empty()
            || req.audio_codec.eq_ignore_ascii_case("opus")
            || req.audio_codec.eq_ignore_ascii_case("auto"))
    {
        LowLatencyOpusEncoder::new(128_000).ok()
    } else {
        None
    };

    let audio_codec_str = if !store.state().settings.audio_enabled || req.audio_codec == "none" {
        "none".to_string()
    } else if opus_encoder.is_some() {
        "opus".to_string()
    } else if req.audio_codec == "adpcm" {
        "adpcm".to_string()
    } else {
        "pcm".to_string()
    };

    let audio_tx = single_tx.clone();
    let audio_stop = stop_flag.clone();
    let start_audio_capture = || if audio_codec_str != "none" {
        let a_tx = audio_tx;
        let a_turn = turn_mgr.clone();
        let a_sess = sess.clone();
        let a_store = store.clone();
        let mode = audio_codec_str.clone();
        match AudioCapturer::start(move |pcm_samples| {
            if audio_stop.load(Ordering::Relaxed) || !a_store.state().settings.audio_enabled {
                return;
            }
            let emit_audio = |codec: AudioCodecId, sample_count: u16, data: Vec<u8>| {
                let pkt = AudioPacket {
                    frame_id: a_sess.next_audio_frame_id.fetch_add(1, Ordering::Relaxed),
                    timestamp_us: now_us(),
                    codec,
                    channels: TARGET_CHANNELS,
                    sample_rate: TARGET_SAMPLE_RATE,
                    sample_count,
                    data,
                };
                let encoded = pkt.encode();
                let seq = a_sess.tx_seq.next(UdpChannel::Audio);
                if let Ok(sealed) = seal_udp_packet(
                    &a_sess.cipher,
                    DIRECTION_S2C,
                    a_sess.session_id,
                    UdpChannel::Audio,
                    seq,
                    &encoded,
                ) {
                    queue_priority_media(&a_sess, &a_turn, &a_tx, sealed);
                }
                // Module A4: Under packet loss, high jitter, or TURN relay, emit 1x lightweight redundant
                // Opus copy (~150B, same frame_id -> deduplicated cleanly by iOS LowLatencyAudioPlayer).
                if codec == AudioCodecId::Opus {
                    let weak_audio_link = (*a_sess.network_feedback.lock().unwrap())
                            .filter(|s| s.received_at.elapsed() < Duration::from_secs(3))
                            .is_some_and(|s| s.loss_pct >= 0.8 || s.delay_gradient_ms >= 20.0);
                    if media_transport(&a_sess, &a_turn).duplicate_opus(weak_audio_link) {
                        let dup_seq = a_sess.tx_seq.next(UdpChannel::Audio);
                        if let Ok(dup_sealed) = seal_udp_packet(
                            &a_sess.cipher,
                            DIRECTION_S2C,
                            a_sess.session_id,
                            UdpChannel::Audio,
                            dup_seq,
                            &encoded,
                        ) {
                            queue_priority_media(&a_sess, &a_turn, &a_tx, dup_sealed);
                        }
                    }
                }
            };

            if mode == "opus" {
                if let Some(ref mut enc) = opus_encoder {
                    if let Ok(opus_bytes) = enc.encode_10ms_stereo(pcm_samples) {
                        emit_audio(AudioCodecId::Opus, (pcm_samples.len() / 2) as u16, opus_bytes);
                        return;
                    }
                }
            }
            if mode == "adpcm" {
                emit_audio(
                    AudioCodecId::ImaAdpcm,
                    (pcm_samples.len() / 2) as u16,
                    encode_stereo_packet(pcm_samples),
                );
            } else {
                // Split 10ms PCM (960 i16) into two 5ms MTU-safe sub-packets (480 i16 = 960B <= 1200B MTU)
                let half = pcm_samples.len() / 2;
                for slice in [&pcm_samples[..half], &pcm_samples[half..]] {
                    if slice.is_empty() {
                        continue;
                    }
                    let mut bytes = Vec::with_capacity(slice.len() * 2);
                    for &s in slice {
                        bytes.extend_from_slice(&s.to_le_bytes());
                    }
                    emit_audio(AudioCodecId::PcmS16Le, (slice.len() / 2) as u16, bytes);
                }
            }
        }) {
            Ok(cap) => Some(cap),
            Err(e) => {
                warn!("WASAPI audio unavailable ({e}), continuing video-only");
                None
            }
        }
    } else {
        None
    };

    let v_stop = stop_flag.clone();
    let v_br = target_bitrate.clone();
    let v_fps = target_fps.clone();
    let v_store = store.clone();
    let v_sess = sess.clone();
    let v_turn = turn_mgr.clone();
    let disp_idx = target.info.index;
    let capture_hwnd = req.capture_hwnd;
    let first_video_frame_id = (format_boundary || capture_hwnd.is_some())
        .then(|| sess.next_video_frame_id.load(Ordering::Acquire));
    let full_range = req.full_range_sdr;
    let nv_caps = lumadesk_encode::nvenc_native::probe_native_nvenc_capabilities();
    let (req_hdr10, req_yuv444) = resolve_stream_color(
        &req,
        &st_settings,
        codec_id,
        nv_caps.supports_hdr10(),
        nv_caps.supports_yuv444(),
    );
    let hw_cursor = capture_hwnd.is_none() && req.hardware_cursor && store.state().settings.hardware_cursor;

    let video_audio_codec = audio_codec_str.clone();
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<VideoInitMeta, String>>(1);

    handle.video_thread = Some(std::thread::Builder::new()
        .name("lumadesk-video".to_string())
        .spawn(move || {
            let send_single = |pkt: Vec<u8>| {
                queue_priority_media(&v_sess, &v_turn, &single_tx, pkt);
            };
            let send_batch = |batch: Vec<Vec<u8>>| {
                if queued_video.swap(true, Ordering::AcqRel) {
                    return false;
                }
                if video_tx.try_send(batch).is_err() {
                    queued_video.store(false, Ordering::Release);
                    return false;
                }
                true
            };
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
            }
            if let Err(e) = run_video_pipeline(
                disp_idx,
                capture_hwnd,
                codec_id,
                req.width,
                req.height,
                fec_enabled,
                full_range,
                req_hdr10,
                req_yuv444,
                hw_cursor,
                extra_flags,
                v_stop.clone(),
                v_br,
                v_fps,
                effective_bitrate,
                &queued_video,
                v_store,
                v_sess.clone(),
                &v_turn,
                &send_single,
                &send_batch,
                video_audio_codec,
                Some(init_tx),
            ) {
                error!("Video pipeline stopped with error: {e:#}");
                v_stop.store(true, Ordering::Relaxed);
            }
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        })?);

    let meta = init_rx
        .recv_timeout(Duration::from_secs(6))
        .map_err(|_| anyhow!("video pipeline init timeout"))?
        .map_err(|msg| anyhow!(msg))?;

    handle.applied_stream_settings = true;
    if st_settings.privacy_mode != "off" {
        apply_privacy_mode(&st_settings.privacy_mode);
    }
    if st_settings.host_mute_enabled {
        if let Err(error) = lumadesk_audio::mute::enable_host_mute() {
            warn!("Host mute enable failed: {error}");
            lumadesk_audio::mute::restore_original_audio_endpoint();
            let mut settings = store.settings();
            settings.host_mute_enabled = false;
            store.update_settings(settings);
            queue_host_mute_failure(&sess, error.to_string());
            queue_host_state(&sess, &store);
        }
    }
    handle.audio_capturer = start_audio_capture();
    let audio_codec_str = if handle.audio_capturer.is_some() {
        audio_codec_str
    } else {
        "none".to_string()
    };

    let started = StreamStartedResponse {
        width: meta.width,
        height: meta.height,
        fps,
        codec: meta.codec,
        audio_codec: audio_codec_str,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
        encoder_name: meta.encoder_name,
        full_range: meta.full_range,
        hdr10: meta.hdr10,
        yuv444: meta.yuv444,
        native_width: meta.native_width,
        native_height: meta.native_height,
        first_video_frame_id,
        desktop_hdr_enabled: target.desktop_hdr_enabled,
        capture_hwnd,
    };

    Ok((started, handle, meta.rect))
}

#[allow(clippy::too_many_arguments)]
fn run_video_pipeline<F1, F2>(
    display_index: u32,
    mut capture_hwnd: Option<u64>,
    requested_codec: VideoCodecId,
    req_w: u32,
    req_h: u32,
    fec_enabled: bool,
    full_range: bool,
    hdr10: bool,
    yuv444: bool,
    hw_cursor: bool,
    _extra_flags: u8,
    stop_flag: Arc<AtomicBool>,
    target_bitrate: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    effective_bitrate: Arc<AtomicU32>,
    queued_video: &AtomicBool,
    store: HostStateStore,
    sess: Arc<ActiveSession>,
    turn_mgr: &TurnRelayManager,
    send_single: &F1,
    send_batch: &F2,
    audio_codec: String,
    init_tx: Option<std::sync::mpsc::SyncSender<Result<VideoInitMeta, String>>>,
) -> Result<()>
where
    F1: Fn(Vec<u8>),
    F2: Fn(Vec<Vec<u8>>) -> bool,
{
    let init_fps = target_fps.load(Ordering::Relaxed);
    let init_br = effective_bitrate.load(Ordering::Relaxed);

    let build_path = |capture_hwnd, try_hdr, br, fps| -> Result<_> {
        let mut cap = if let Some(hwnd) = capture_hwnd {
            ScreenCapturer::new_for_window(display_index, hwnd)?
        } else {
            ScreenCapturer::new_with_options(display_index, try_hdr, hw_cursor)?
        };
        let build = |cap: &ScreenCapturer, codec, hdr| -> Result<_> {
            let src_width = cap.target.info.width;
            let src_height = cap.target.info.height;
            let (ow, oh) = fit_stream_resolution(src_width, src_height, req_w, req_h)?;
            let config = EncoderConfig {
                codec,
                src_width,
                src_height,
                out_width: ow,
                out_height: oh,
                fps,
                bitrate_kbps: br,
                full_range,
                hdr10: hdr,
                yuv444,
            };
            let encoder = VideoEncoder::new(config, Some(&cap.device), Some(&cap.context))?;
            Ok((encoder, ow, oh))
        };

        if try_hdr && capture_hwnd.is_none() && cap.target.desktop_hdr_enabled != Some(false) {
            let hdr_path = (|| -> Result<_> {
                if !matches!(cap.capture_frame(300)?, CaptureResult::Frame(_)) || !cap.has_fp16_frame() {
                    return Err(anyhow!("desktop capture did not provide an FP16 surface"));
                }
                let (mut encoder, w, h) = build(&cap, requested_codec, true)?;
                if !encoder.is_hdr10 {
                    return Err(anyhow!("native HDR10 encoder unavailable"));
                }
                encoder.validate_hdr_capture(&cap.last_frame().context("missing FP16 frame")?)?;
                Ok((encoder, w, h))
            })();
            match hdr_path {
                Ok((encoder, w, h)) => return Ok((cap, encoder, requested_codec, w, h)),
                Err(e) => warn!("HDR capture path unavailable ({e:#}), using SDR"),
            }
            drop(cap);
            cap = ScreenCapturer::new_with_options(display_index, false, hw_cursor)?;
        }
        let (encoder, codec, w, h) = match build(&cap, requested_codec, false) {
            Ok((encoder, w, h)) => (encoder, requested_codec, w, h),
            Err(e) if requested_codec == VideoCodecId::Hevc => {
                warn!("HEVC encoder init failed ({e}), automatically falling back to H.264");
                let (encoder, w, h) = build(&cap, VideoCodecId::H264, false)?;
                (encoder, VideoCodecId::H264, w, h)
            }
            Err(e) => return Err(e),
        };
        Ok((cap, encoder, codec, w, h))
    };

    let (mut capturer, mut encoder, mut codec_id, mut out_w, mut out_h) = match build_path(capture_hwnd, hdr10, init_br, init_fps) {
        Ok(path) => path,
        Err(e) => {
            if let Some(tx) = init_tx {
                let _ = tx.send(Err(format!("{e:#}")));
            }
            return Err(e);
        }
    };
    let mut extra_flags = (if full_range && !encoder.is_hdr10 {
        VIDEO_FLAG_FULL_RANGE
    } else {
        0
    }) | (if encoder.is_hdr10 { VIDEO_FLAG_HDR10 } else { 0 })
        | (if encoder.is_yuv444 { VIDEO_FLAG_YUV444 } else { 0 });

    let codec_str = if codec_id == VideoCodecId::Hevc {
        "hevc".to_string()
    } else {
        "h264".to_string()
    };
    store.update_telemetry(|t| {
        t.codec = if codec_id == VideoCodecId::Hevc {
            "HEVC".to_string()
        } else {
            "H.264".to_string()
        };
        t.encoder_name = encoder.encoder_name.clone();
        t.width = out_w;
        t.height = out_h;
    });
    if let Some(tx) = init_tx {
        let (native_width, native_height) = capturer.native_size();
        let _ = tx.send(Ok(VideoInitMeta {
            width: out_w,
            height: out_h,
            native_width,
            native_height,
            rect: capturer.target.rect,
            encoder_name: encoder.encoder_name.clone(),
            codec: codec_str,
            hdr10: encoder.is_hdr10,
            yuv444: encoder.is_yuv444,
            full_range: full_range && !encoder.is_hdr10,
        }));
    }

    sess.recent_shards.lock().unwrap().clear();
    let mut last_applied_br = init_br;
    let mut last_applied_fps = init_fps;
    let mut gcc = GccRateController::new(init_br);
    let mut last_pressure = turn_mgr.video_backpressure();
    let mut last_feedback_at = None;
    let mut frame_timer = HighResFrameTimer::new();
    let mut stat_window_start = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_bytes = 0usize;
    let mut stat_encode_ms_sum = 0.0f64;
    let mut cpu_bgra_fallback = Vec::new();
    let mut scaled_bgra_fallback = Vec::new();
    let mut cpu_nv12_fallback = Vec::new();
    let mut last_frame_sent = Instant::now();

    encoder.force_keyframe();

    while !stop_flag.load(Ordering::Relaxed) {
        let cur_fps = target_fps.load(Ordering::Relaxed).clamp(15, 144);
        let frame_interval = Duration::from_micros(1_000_000 / cur_fps as u64);

        let transport = media_transport(&sess, turn_mgr);
        let requested_br = transport.bitrate_ceiling(target_bitrate.load(Ordering::Relaxed));
        let feedback = (*sess.network_feedback.lock().unwrap())
            .filter(|sample| sample.received_at.elapsed() < Duration::from_secs(3));
        let loss_pct = feedback.map_or(0.0, |sample| sample.loss_pct);
        let delay_grad_ms = feedback.map_or(0.0, |sample| sample.delay_gradient_ms);
        let fec_loss_pct = transport.fec_loss(loss_pct, delay_grad_ms);
        let pressure = turn_mgr.video_backpressure();
        let under_pressure = transport == MediaTransport::TurnStream && pressure != last_pressure;
        last_pressure = pressure;
        if under_pressure {
            gcc.on_stream_backpressure();
        }
        let effective_br = match feedback {
            Some(sample) if Some(sample.received_at) != last_feedback_at && !under_pressure => {
                last_feedback_at = Some(sample.received_at);
                gcc.update(requested_br, sample.loss_pct, sample.delay_gradient_ms)
            }
            _ => gcc.limit_to(requested_br),
        };
        effective_bitrate.store(effective_br, Ordering::Relaxed);

        if effective_br < last_applied_br || effective_br - last_applied_br >= 500 || cur_fps != last_applied_fps {
            encoder.set_bitrate_and_fps(effective_br, cur_fps);
            last_applied_br = effective_br;
            last_applied_fps = cur_fps;
        }

        let encode_ready = !queued_video.load(Ordering::Acquire);
        let (recovery, need_keyframe) = if encode_ready {
            (
                std::mem::take(&mut *sess.recovery.lock().unwrap()),
                sess.keyframe_requested.swap(false, Ordering::Relaxed),
            )
        } else {
            (FrameRecovery::None, false)
        };
        let refresh_frame = need_keyframe || !matches!(recovery, FrameRecovery::None);
        if need_keyframe
            || match recovery {
                FrameRecovery::None => false,
                FrameRecovery::Invalidate(timestamp) => !encoder.invalidate_ref_frame(timestamp),
                FrameRecovery::Keyframe => true,
            }
        {
            encoder.force_keyframe();
        }

        if let Some(hwnd) = capture_hwnd {
            if let Some(rect) = capturer.current_window_rect(hwnd) {
                *sess.active_display_rect.lock().unwrap() = rect;
            }
        }
        let timeout_ms = (frame_interval.as_millis() as u32).clamp(3, 16);
        let mut captured = capturer.capture_frame(timeout_ms)?;
        if matches!(captured, CaptureResult::Frame(_)) && encoder.is_hdr10 != capturer.has_fp16_frame() {
            captured = CaptureResult::DeviceLost;
        }
        let tex_opt = match captured {
            CaptureResult::Frame(t) => Some(t),
            CaptureResult::Timeout => {
                if refresh_frame || last_frame_sent.elapsed() > Duration::from_millis(180) {
                    capturer.last_frame()
                } else {
                    None
                }
            }
            CaptureResult::DeviceLost => {
                warn!("GPU DeviceLost/resolution change detected, rebuilding ScreenCapturer + VideoEncoder cleanly...");
                drop(encoder);
                drop(capturer);
                std::thread::sleep(Duration::from_millis(250));
                let rebuilt = build_path(capture_hwnd, hdr10, last_applied_br, cur_fps)
                    .or_else(|_| {
                        std::thread::sleep(Duration::from_millis(250));
                        build_path(capture_hwnd, false, last_applied_br, cur_fps)
                    })
                    .or_else(|error| {
                        if capture_hwnd.take().is_some() {
                            queue_window_notice(&sess, "所选窗口已不可用，已恢复整个桌面的采集");
                            build_path(None, false, last_applied_br, cur_fps)
                        } else {
                            Err(error)
                        }
                    });
                match rebuilt {
                    Ok((new_cap, new_enc, new_codec, next_w, next_h)) => {
                        out_w = next_w;
                        out_h = next_h;
                        codec_id = new_codec;
                        capturer = new_cap;
                        encoder = new_enc;
                        *sess.active_display_rect.lock().unwrap() = capturer.target.rect;
                        extra_flags = (if full_range && !encoder.is_hdr10 {
                            VIDEO_FLAG_FULL_RANGE
                        } else {
                            0
                        }) | (if encoder.is_hdr10 { VIDEO_FLAG_HDR10 } else { 0 })
                            | (if encoder.is_yuv444 { VIDEO_FLAG_YUV444 } else { 0 });
                        store.update_telemetry(|t| {
                            t.encoder_name = encoder.encoder_name.clone();
                            t.codec = if codec_id == VideoCodecId::Hevc { "HEVC" } else { "H.264" }.to_owned();
                            t.width = out_w;
                            t.height = out_h;
                        });
                        sess.recent_shards.lock().unwrap().clear();
                        *sess.recovery.lock().unwrap() = FrameRecovery::None;
                        encoder.force_keyframe();
                        frame_timer.reset();
                        // Notify iOS of updated resolution/native monitor dimensions so cursor & touch mapping stay exact.
                        let (native_width, native_height) = capturer.native_size();
                        let refreshed = StreamStartedResponse {
                            width: out_w,
                            height: out_h,
                            fps: cur_fps,
                            codec: if codec_id == VideoCodecId::Hevc { "hevc" } else { "h264" }.to_string(),
                            audio_codec: audio_codec.clone(),
                            sample_rate: TARGET_SAMPLE_RATE,
                            channels: TARGET_CHANNELS,
                            encoder_name: encoder.encoder_name.clone(),
                            full_range: full_range && !encoder.is_hdr10,
                            hdr10: encoder.is_hdr10,
                            yuv444: encoder.is_yuv444,
                            native_width,
                            native_height,
                            first_video_frame_id: capture_hwnd.map(|_| sess.next_video_frame_id.load(Ordering::Acquire)),
                            desktop_hdr_enabled: capturer.target.desktop_hdr_enabled,
                            capture_hwnd,
                        };
                        if let Ok(p) = encode_control_payload(ControlMsgType::StreamStarted, &refreshed) {
                            sess.arq_control.lock().unwrap().queue_message(&p);
                        }
                    }
                    Err(e) => return Err(e.context("video pipeline rebuild failed")),
                }
                None
            }
        };

        // Hardware Cursor Separation: ship cursor shape changes over ARQ + 12B pos over CursorPos (0x13)
        if hw_cursor {
            if let Some(cu) = capturer.take_cursor_update() {
                if let Some(shape) = cu.shape_changed {
                    let deflated = compress_raw_deflate(&shape.rgba32);
                    let shape_msg = CursorShapeMsg {
                        shape_id: shape.shape_id,
                        width: shape.width,
                        height: shape.height,
                        hotspot_x: shape.hotspot_x,
                        hotspot_y: shape.hotspot_y,
                        rgba_deflate_b64: base64::engine::general_purpose::STANDARD.encode(deflated),
                    };
                    if let Ok(p) = encode_control_payload(ControlMsgType::CursorShape, &shape_msg) {
                        sess.arq_control.lock().unwrap().queue_message(&p);
                    }
                }
                let cseq = sess.cursor_seq.fetch_add(1, Ordering::Relaxed);
                let pos_pkt = CursorPosPacket {
                    cursor_seq: cseq,
                    shape_id: cu.shape_id,
                    x_norm: cu.x_norm,
                    y_norm: cu.y_norm,
                };
                let seq = sess.tx_seq.next(UdpChannel::CursorPos);
                if let Ok(sealed) = seal_udp_packet(
                    &sess.cipher,
                    DIRECTION_S2C,
                    sess.session_id,
                    UdpChannel::CursorPos,
                    seq,
                    &pos_pkt.encode(),
                ) {
                    send_single(sealed);
                }
            }
        }

        if let Some(tex) = tex_opt.filter(|_| encode_ready) {
            let t_enc = Instant::now();
            let ts_us = now_us();
            let encoded_frames = match encoder.encode_d3d11_texture(&capturer.context, &tex, ts_us)
            {
                Ok(v) => v,
                Err(e) if !encoder.is_hdr10 && !encoder.is_yuv444 => {
                    let (w, h) = capturer.copy_to_cpu_bgra(&tex, &mut cpu_bgra_fallback)?;
                    let bgra = if w == out_w && h == out_h {
                        &cpu_bgra_fallback
                    } else {
                        scale_bgra(
                            &cpu_bgra_fallback, (w as usize, h as usize),
                            &mut scaled_bgra_fallback, (out_w as usize, out_h as usize),
                        );
                        &scaled_bgra_fallback
                    };
                    bgra_to_nv12_cpu(bgra, out_w as usize, out_h as usize, &mut cpu_nv12_fallback);
                    encoder.encode_nv12(&cpu_nv12_fallback, ts_us)
                        .with_context(|| format!("GPU encoding failed ({e:#}) and CPU fallback failed"))?
                }
                Err(e) => return Err(e.context("advanced video encoding failed")),
            };
            let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

            for ef in encoded_frames {
                let frame_id = sess.next_video_frame_id.fetch_add(1, Ordering::Relaxed);
                stat_frames += 1;
                stat_bytes += ef.data.len();
                stat_encode_ms_sum += enc_ms;
                last_frame_sent = Instant::now();

                let shards = packetize_video_frame(
                    frame_id,
                    ef.timestamp_us,
                    codec_id,
                    ef.is_keyframe,
                    extra_flags,
                    &ef.data,
                    fec_enabled && transport != MediaTransport::TurnStream,
                    fec_loss_pct,
                )?;
                sess.recent_shards
                    .lock()
                    .unwrap()
                    .insert(frame_id, ef.timestamp_us, shards.clone());

                let mut batch = Vec::with_capacity(shards.len());
                for shard in shards {
                    let seq = sess.tx_seq.next(UdpChannel::Video);
                    let sealed = seal_udp_packet(
                        &sess.cipher,
                        DIRECTION_S2C,
                        sess.session_id,
                        UdpChannel::Video,
                        seq,
                        &shard.encode(),
                    )?;
                    batch.push(sealed);
                }
                if !send_batch(batch) {
                    sess.keyframe_requested.store(true, Ordering::Relaxed);
                }
            }
        }

        if stat_window_start.elapsed() >= Duration::from_secs(1) {
            let secs = stat_window_start.elapsed().as_secs_f32().max(0.001);
            let measured_fps = stat_frames as f32 / secs;
            let mbps = (stat_bytes as f32 * 8.0) / (secs * 1_000_000.0);
            let avg_enc = if stat_frames > 0 {
                (stat_encode_ms_sum / stat_frames as f64) as f32
            } else {
                0.0
            };
            store.update_telemetry(|t| {
                t.fps = measured_fps;
                t.bitrate_mbps = mbps;
                t.encode_ms = avg_enc;
            });
            stat_window_start = Instant::now();
            stat_frames = 0;
            stat_bytes = 0;
            stat_encode_ms_sum = 0.0;
        }

        frame_timer.wait_next_frame(frame_interval);
    }

    Ok(())
}

pub fn send_sas_via_service_pipe() -> bool {
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(r"\\.\pipe\lumadesk-ipc-v1")
    {
        Ok(mut pipe) => pipe.write_all(b"{\"cmd\":\"send_sas\"}\n").is_ok(),
        Err(_) => false,
    }
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod stream_pipeline_tests {
    use super::*;

    #[test]
    fn sdr_420_constraint_overrides_stock_color_preferences_for_one_session() {
        let mut request: StartStreamRequest = serde_json::from_value(serde_json::json!({
            "display_index": 0, "codec": "h264", "width": 1280, "height": 720, "fps": 30,
            "bitrate_kbps": 5000, "audio_codec": "none",
        }))
        .unwrap();
        let settings = HostSettings {
            hdr_enabled: true,
            true_color_444: true,
            ..HostSettings::default()
        };
        assert!(!request.sdr_420_only);
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::H264, true, true), (false, true));
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::Hevc, true, false), (true, false));
        request.hdr10 = Some(false);
        request.yuv444 = Some(false);
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::Hevc, true, true), (false, false));
        request.yuv444 = Some(true);
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::H264, true, true), (false, true));
        request.hdr10 = Some(true);
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::Hevc, true, false), (true, false));

        request.sdr_420_only = true;
        request.yuv444 = Some(true);
        request.hdr10 = Some(true);
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::H264, true, true), (false, false));
        assert_eq!(resolve_stream_color(&request, &settings, VideoCodecId::Hevc, true, true), (false, false));
    }

    #[test]
    fn stream_size_preserves_desktop_aspect_and_even_encoder_bounds() {
        assert_eq!(fit_stream_resolution(3840, 2160, 1920, 1200).unwrap(), (1920, 1080));
        assert_eq!(fit_stream_resolution(1080, 1920, 1280, 720).unwrap(), (404, 720));
        assert_eq!(fit_stream_resolution(1921, 1081, 0, 0).unwrap(), (1920, 1080));
        assert_eq!(fit_stream_resolution(3440, 1440, 0, 720).unwrap(), (1720, 720));
        assert!(fit_stream_resolution(1920, 1080, 300, 240).is_err());
        assert!(fit_stream_resolution(0, 1080, 0, 0).is_err());

        let mut scaled = Vec::new();
        scale_bgra(&[1, 2, 3, 4, 5, 6, 7, 8], (2, 1), &mut scaled, (1, 1));
        assert_eq!(scaled, [1, 2, 3, 4]);
    }

    #[test]
    fn recovery_tracks_exact_timestamps_and_resets_across_video_paths() {
        let mut cache = RecentShardsCache::new();
        for id in 1..=90 {
            cache.insert(id, u64::from(id) * 7_231, Vec::new());
        }
        assert_eq!(cache.evicted_timestamp_for(78), Some(78 * 7_231));
        assert_eq!(cache.evicted_timestamp_for(79), None);
        assert_eq!(cache.evicted_timestamp_for(14), None);
        let mut recovery = FrameRecovery::None;
        let lost = cache.evicted_timestamp_for(78).unwrap();
        recovery.record(lost);
        recovery.record(lost);
        assert!(matches!(recovery, FrameRecovery::Invalidate(timestamp) if timestamp == lost));
        recovery.record(cache.evicted_timestamp_for(77).unwrap());
        assert!(matches!(recovery, FrameRecovery::Keyframe));
        cache.clear();
        assert_eq!(cache.evicted_timestamp_for(78), None);
    }
}

#[cfg(test)]
mod gate3_mtu_tests {
    use super::*;

    #[test]
    fn gate3_all_media_udp_packets_strictly_within_1200_mtu() {
        let key = [0x42u8; 32];
        let cipher = SessionCipher::new(&key);

        // 1. Video shard (large 120KB keyframe -> packetized shards)
        let big_frame = vec![0xABu8; 110_000];
        let shards = packetize_video_frame(
            1,
            1000,
            VideoCodecId::Hevc,
            true,
            VIDEO_FLAG_FULL_RANGE,
            &big_frame,
            true,
            0.25,
        )
        .unwrap();
        for (i, shard) in shards.iter().enumerate() {
            let sealed = seal_udp_packet(
                &cipher,
                DIRECTION_S2C,
                1,
                UdpChannel::Video,
                (i + 1) as u64,
                &shard.encode(),
            )
            .unwrap();
            let ipv4_peer = "192.0.2.1:47990".parse().unwrap();
            let ipv6_peer = "[2001:db8::1]:47990".parse().unwrap();
            const IPV6_UDP: usize = 48;
            assert_eq!(shard.data.len(), 1100);
            assert_eq!(sealed.len(), 1156);
            assert_eq!(crate::turn::build_send_indication(ipv4_peer, &sealed).len() + IPV6_UDP, 1240);
            assert_eq!(crate::turn::build_send_indication(ipv6_peer, &sealed).len() + IPV6_UDP, 1252);
        }

        // 2. Opus 10ms stereo audio packet
        let mut opus = LowLatencyOpusEncoder::new(128_000).unwrap();
        let pcm_10ms: Vec<i16> = (0..960).map(|i| ((i * 73) % 20000) as i16).collect();
        let opus_bytes = opus.encode_10ms_stereo(&pcm_10ms).unwrap();
        let opus_pkt = AudioPacket {
            frame_id: 1,
            timestamp_us: 1000,
            codec: AudioCodecId::Opus,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 480,
            data: opus_bytes,
        };
        let sealed_opus = seal_udp_packet(
            &cipher,
            DIRECTION_S2C,
            1,
            UdpChannel::Audio,
            1,
            &opus_pkt.encode(),
        )
        .unwrap();
        assert!(
            sealed_opus.len() <= 1200,
            "Gate 3 VIOLATION: Opus packet {} bytes > 1200B MTU",
            sealed_opus.len()
        );

        // 3. 5ms split PCM stereo audio packet (960B payload + header + AES-GCM)
        let pcm_5ms_bytes = vec![0u8; 480 * 2]; // 240 stereo frames = 480 i16 = 960 bytes
        let pcm_pkt = AudioPacket {
            frame_id: 2,
            timestamp_us: 2000,
            codec: AudioCodecId::PcmS16Le,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 240,
            data: pcm_5ms_bytes,
        };
        let sealed_pcm = seal_udp_packet(
            &cipher,
            DIRECTION_S2C,
            1,
            UdpChannel::Audio,
            2,
            &pcm_pkt.encode(),
        )
        .unwrap();
        assert!(
            sealed_pcm.len() <= 1200,
            "Gate 3 VIOLATION: 5ms PCM packet {} bytes > 1200B MTU",
            sealed_pcm.len()
        );

        // 4. IMA-ADPCM 10ms stereo audio packet
        let adpcm_pkt = AudioPacket {
            frame_id: 3,
            timestamp_us: 3000,
            codec: AudioCodecId::ImaAdpcm,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 480,
            data: encode_stereo_packet(&pcm_10ms),
        };
        let sealed_adpcm = seal_udp_packet(
            &cipher,
            DIRECTION_S2C,
            1,
            UdpChannel::Audio,
            3,
            &adpcm_pkt.encode(),
        )
        .unwrap();
        assert!(
            sealed_adpcm.len() <= 1200,
            "Gate 3 VIOLATION: ADPCM packet {} bytes > 1200B MTU",
            sealed_adpcm.len()
        );

        println!(
            "Gate 3 PASS: max video_shard<=1200B, opus={}B, pcm_5ms={}B, adpcm={}B",
            sealed_opus.len(),
            sealed_pcm.len(),
            sealed_adpcm.len()
        );
    }
}
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_udp_client;
#[cfg(test)]
mod loopback_tests;
#[cfg(test)]
mod native_controller_loopback;
