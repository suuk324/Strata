use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use lumadesk_audio::opus_enc::LowLatencyOpusEncoder;
use lumadesk_audio::{AudioCapturer, TARGET_CHANNELS, TARGET_SAMPLE_RATE};
use lumadesk_capture::{
    capture_desktop_thumbnail_jpeg, detect_best_gpu_name, enumerate_displays, CaptureResult,
    ScreenCapturer,
};
use lumadesk_encode::{bgra_to_nv12_cpu, EncoderConfig, VideoEncoder};
use lumadesk_input::{
    get_clipboard_text, lock_workstation, set_clipboard_text, switch_foreground_ime_english,
    InputInjector,
};
use lumadesk_proto::arq::{
    ArqPacket, ArqStreamEngine, STREAM_CONTROL, STREAM_FILE, STREAM_TERMINAL,
};
use lumadesk_proto::audio_codec::encode_stereo_packet;
use lumadesk_proto::control::{
    decode_control_payload, encode_control_payload, AudioControlMsg, AuthRequest, AuthResponse,
    ClientHello, ClipboardSync, ControlMsgType, CursorShapeMsg, FileChunkMsg, FileCompleteMsg,
    FileDownloadReq, FileListReq, FileUploadInit, HostCapabilities, PingPong, PowerActionMsg,
    PrivacyModeMsg, ServerHello, StartStreamRequest, StatsReport, StreamStartedResponse,
    TerminalDataMsg, TerminalOpenMsg, ThumbnailResponse, UpdateStreamConfig,
};
use lumadesk_proto::crypto::{
    random_bytes, EphemeralKeyPair, ReplayWindow, SessionCipher, DIRECTION_C2S, DIRECTION_S2C,
};
use lumadesk_proto::media::{
    build_plain_udp_packet, decode_input_batch, open_udp_packet, packetize_video_frame,
    seal_udp_packet, AudioCodecId, AudioPacket, CursorPosPacket, InputEvent, NackBitmapPacket,
    UdpChannel, UdpEnvelopeHeader, VideoCodecId, VideoShard, UDP_HEADER_LEN, VIDEO_FLAG_FULL_RANGE,
    VIDEO_FLAG_HDR10, VIDEO_FLAG_YUV444,
};
use lumadesk_proto::ratelimit::AuthRateLimiter;
use lumadesk_proto::{MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};
use rand::Rng;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use windows::Win32::Networking::WinSock::{WSAIoctl, SIO_UDP_CONNRESET, SOCKET};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

use crate::discovery::{
    collect_host_ip_inventory, spawn_bonjour_hot_reloader, spawn_lan_discovery,
};
use crate::file_transfer::{list_directory, FileTransferManager};
use crate::pacer::{compress_raw_deflate, GccRateController, HighResFrameTimer};
use crate::privacy::{apply_privacy_mode, disable_privacy_curtain};
use crate::signaling::spawn_emqx_signaling_daemon;
use crate::state::HostStateStore;
use crate::stun::{
    classify_nat, is_stun_packet, parse_stun_binding_response, probe_stun_bypassing_tun,
    send_stun_probes_on_socket,
};
use crate::terminal::RemoteTerminalSession;
use crate::turn::{
    canonical_socket_addr, is_turn_control_or_indication, parse_channel_data, parse_turn_message,
    send_normalized, spawn_turn_relay_daemon, try_send_normalized, TurnMessage, TurnRelayManager,
};

/// Disables Windows `WSAECONNRESET (10054)` on a shared UDP socket so an ICMP Port Unreachable
/// from one peer never crashes `recv_from` for active peers or STUN probes.
pub fn disable_udp_connreset(sock: &std::net::UdpSocket) {
    unsafe {
        let raw = SOCKET(sock.as_raw_socket() as usize);
        let mut new_behavior: u32 = 0; // FALSE
        let mut bytes_returned: u32 = 0;
        let rc = WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            Some((&mut new_behavior as *mut u32).cast()),
            std::mem::size_of::<u32>() as u32,
            None,
            0,
            &mut bytes_returned,
            None,
            None,
        );
        if rc != 0 {
            debug!("WSAIoctl(SIO_UDP_CONNRESET, FALSE) returned {rc}");
        }
    }
}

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

/// Recent encoded video shards ring buffer (12 frames) for LAN NACK selective retransmission.
struct RecentShardsCache {
    frames: VecDeque<(u32, Vec<VideoShard>)>,
}

impl RecentShardsCache {
    fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(16),
        }
    }

    fn insert(&mut self, frame_id: u32, shards: Vec<VideoShard>) {
        if self.frames.len() >= 12 {
            self.frames.pop_front();
        }
        self.frames.push_back((frame_id, shards));
    }

    fn find_missing(&self, nack: &NackBitmapPacket) -> Vec<VideoShard> {
        let Some((_, shards)) = self.frames.iter().find(|(fid, _)| *fid == nack.frame_id) else {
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
}

struct PendingSession {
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

struct ActiveSession {
    session_id: u32,
    client_id: String,
    client_name: String,
    cipher: SessionCipher,
    client_addr: Mutex<SocketAddr>,
    tx_seq: ChannelSeqCounters,
    replay_windows: Mutex<HashMap<u8, ReplayWindow>>,
    arq_control: Mutex<ArqStreamEngine>,
    arq_file: Mutex<ArqStreamEngine>,
    arq_terminal: Mutex<ArqStreamEngine>,
    keyframe_requested: AtomicBool,
    rfi_invalidate_ts: AtomicU64,
    last_stream_req: Mutex<Option<StartStreamRequest>>,
    loss_pct_x100: AtomicU32,
    delay_grad_x100: AtomicU32,
    cursor_seq: AtomicU32,
    last_rx_unix_ms: AtomicU64,
    input_idle_released: AtomicBool,
    input_tx: mpsc::Sender<InputTaskCmd>,
    recent_shards: Mutex<RecentShardsCache>,
    active_display_rect: Arc<Mutex<lumadesk_capture::RECT>>,
    stream_worker: Mutex<Option<StreamPipelineHandle>>,
    file_manager: Mutex<FileTransferManager>,
    terminals: Mutex<HashMap<u32, RemoteTerminalSession>>,
    clip_stop: Arc<AtomicBool>,
    last_remote_clip: Arc<Mutex<String>>,
}

enum InputTaskCmd {
    Events(Vec<InputEvent>),
    ReleaseAll,
}

pub struct HostServer {
    pub store: HostStateStore,
    pub gpu_name: String,
    pub bonjour_active: Arc<AtomicBool>,
    pub signaling_online: Arc<AtomicBool>,
    pub stun_public_addr: Arc<Mutex<Option<String>>>,
    pub nat_type: Arc<Mutex<String>>,
    pub turn_mgr: TurnRelayManager,
    force_disconnect_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    udp_socket_ref: Arc<Mutex<Option<Arc<UdpSocket>>>>,
}

impl HostServer {
    pub fn new(store: HostStateStore) -> Self {
        let gpu_name = detect_best_gpu_name();
        Self {
            store,
            gpu_name,
            bonjour_active: Arc::new(AtomicBool::new(false)),
            signaling_online: Arc::new(AtomicBool::new(false)),
            stun_public_addr: Arc::new(Mutex::new(None)),
            nat_type: Arc::new(Mutex::new("检测中".to_string())),
            turn_mgr: TurnRelayManager::new(),
            force_disconnect_tx: Arc::new(Mutex::new(None)),
            udp_socket_ref: Arc::new(Mutex::new(None)),
        }
    }

    pub fn live_turn_relay_addr(&self) -> Option<String> {
        self.turn_mgr.active_relayed_addr()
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

    pub fn disconnect_active_client(&self) {
        if let Some(tx) = self.force_disconnect_tx.lock().unwrap().as_ref() {
            let _ = tx.try_send(());
        }
    }

    pub fn graceful_shutdown(&self) {
        self.disconnect_active_client();
        disable_privacy_curtain();
        lumadesk_audio::mute::restore_original_audio_endpoint();
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }

    /// Exposes the bound shared single-UDP socket (47990) for STUN & WAN hole punching (M5).
    pub fn shared_udp_socket(&self) -> Option<Arc<UdpSocket>> {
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

        let udp_socket = Arc::new(
            bind_dual_stack_udp(settings.media_port)
                .with_context(|| format!("Failed to bind single UDP port {}", settings.media_port))?,
        );
        *self.udp_socket_ref.lock().unwrap() = Some(udp_socket.clone());

        // Stage 1: Shared-socket STUN NAT classifier + TUN-bypassed physical NIC cross-check
        let (stun_resp_tx, mut stun_resp_rx) = mpsc::channel::<SocketAddr>(32);
        let active_stun_txs: Arc<Mutex<Vec<[u8; 12]>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let stun_sock = udp_socket.clone();
            let stun_store = self.store.clone();
            let stun_addr_out = self.stun_public_addr.clone();
            let nat_type_out = self.nat_type.clone();
            let stun_txs_ref = active_stun_txs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut ticker = tokio::time::interval(Duration::from_secs(60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    let servers = stun_store.state().settings.stun_servers;
                    while stun_resp_rx.try_recv().is_ok() {}
                    let tx_ids = send_stun_probes_on_socket(&stun_sock, &servers).await;
                    *stun_txs_ref.lock().unwrap() = tx_ids;
                    let mut mapped: Vec<SocketAddr> = Vec::new();
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(1600);
                    while tokio::time::Instant::now() < deadline && mapped.len() < 3 {
                        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                        match tokio::time::timeout(rem, stun_resp_rx.recv()).await {
                            Ok(Some(addr)) => {
                                if !mapped.contains(&addr) {
                                    mapped.push(addr);
                                }
                            }
                            _ => break,
                        }
                    }
                    let inv = collect_host_ip_inventory();
                    let mut nat = classify_nat(&mapped);
                    let mut pub_addr = mapped.first().map(|a| a.to_string());
                    if inv.tun_proxy_detected || mapped.len() < 2 {
                        if let Some(lan_v4) = inv
                            .lan_ipv4s
                            .first()
                            .and_then(|s| s.parse::<Ipv4Addr>().ok())
                        {
                            let phys = probe_stun_bypassing_tun(&servers, lan_v4).await;
                            if !phys.mapped_addrs.is_empty() {
                                if pub_addr.is_none() || inv.tun_proxy_detected {
                                    pub_addr = phys.mapped_addrs.first().map(|a| a.to_string());
                                }
                                if phys.mapped_addrs.len() >= 2 {
                                    nat = phys.nat_type;
                                }
                            }
                        }
                    }
                    info!(
                        "STUN NAT probe result: public={:?}, nat={:?} (shared_replies={}, tun={})",
                        pub_addr,
                        nat,
                        mapped.len(),
                        inv.tun_proxy_detected
                    );
                    *stun_addr_out.lock().unwrap() = pub_addr;
                    *nat_type_out.lock().unwrap() = nat.label().to_string();
                }
            });
        }

        // Stage 4 (Route 3A · BYOR): Shared-socket TURN relay lifecycle daemon
        let (turn_ctrl_tx, turn_ctrl_rx) = mpsc::channel::<(SocketAddr, TurnMessage)>(32);
        spawn_turn_relay_daemon(
            self.store.clone(),
            udp_socket.clone(),
            self.turn_mgr.clone(),
            turn_ctrl_rx,
        );

        spawn_emqx_signaling_daemon(
            self.store.clone(),
            udp_socket.clone(),
            self.stun_public_addr.clone(),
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

        let (force_disc_tx, mut force_disc_rx) = mpsc::channel::<()>(4);
        *self.force_disconnect_tx.lock().unwrap() = Some(force_disc_tx);

        let (clip_tx, mut clip_rx) = mpsc::channel::<(u32, String)>(16);

        let mut pending_sessions: HashMap<u32, PendingSession> = HashMap::new();
        let mut active_session: Option<Arc<ActiveSession>> = None;
        let mut rate_limiter = AuthRateLimiter::new();

        let mut buf = vec![0u8; 65536];
        let mut arq_tick = tokio::time::interval(Duration::from_millis(20));
        arq_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = force_disc_rx.recv() => {
                    if let Some(sess) = active_session.take() {
                        info!("Force-disconnecting active session {}", sess.session_id);
                        self.teardown_session(sess, &udp_socket, true).await;
                    }
                }
                Some((sid, clip_text)) = clip_rx.recv() => {
                    if let Some(ref sess) = active_session {
                        if sess.session_id == sid && self.store.state().settings.allow_clipboard {
                            let msg = ClipboardSync { text: clip_text };
                            if let Ok(payload) = encode_control_payload(ControlMsgType::ClipboardSync, &msg) {
                                sess.arq_control.lock().unwrap().queue_message(&payload);
                                flush_active_arq(sess, &udp_socket, &self.turn_mgr).await;
                            }
                        }
                    }
                }
                _ = arq_tick.tick() => {
                    let now = Instant::now();
                    // Prune expired pending handshakes (>15s)
                    pending_sessions.retain(|_, p| now.duration_since(p.created_at) < Duration::from_secs(15));
                    // Retransmit / flush pending ARQ responses (e.g. AuthResponse)
                    for pend in pending_sessions.values_mut() {
                        flush_pending_arq(pend, &udp_socket, &self.turn_mgr).await;
                    }
                    // Flush active session ARQ streams + check watchdogs
                    let mut should_drop = false;
                    if let Some(ref sess) = active_session {
                        flush_active_arq(sess, &udp_socket, &self.turn_mgr).await;
                        let idle_ms = now_ms().saturating_sub(sess.last_rx_unix_ms.load(Ordering::Relaxed));
                        if idle_ms > 3_000 && !sess.input_idle_released.swap(true, Ordering::Relaxed) {
                            warn!("Session {} idle >3s, releasing held input keys safely", sess.session_id);
                            let _ = sess.input_tx.try_send(InputTaskCmd::ReleaseAll);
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
                recv_res = udp_socket.recv_from(&mut buf) => {
                    let Ok((raw_len, raw_peer)) = recv_res else {
                        continue;
                    };
                    // Stage 4 (Route 3A): Demux RFC 5766 TURN ChannelData / Control / DataIndication ONLY
                    // when the datagram originates from our configured TURN server (note: V5 UDP_MAGIC "LD"
                    // is 0x4C44 which overlaps 0x4000..=0x7FFF ChannelData, so source-addr check is mandatory!).
                    let mut unwrapped_owned: Option<Vec<u8>> = None;
                    let mut peer = canonical_socket_addr(raw_peer);
                    let from_turn_server = self.turn_mgr.is_from_server(raw_peer);
                    if from_turn_server {
                        if let Some((ch, inner)) = parse_channel_data(&buf[..raw_len]) {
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
                                        // Auto-upgrade this relayed peer to 4-byte ChannelData framing
                                        if let Some((turn_srv, bind_pkt)) = self.turn_mgr.register_relayed_peer(peer_addr) {
                                            let _ = send_normalized(&udp_socket, turn_srv, &bind_pkt).await;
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
                        let txs = active_stun_txs.lock().unwrap();
                        let matched = txs.iter().find_map(|tx| {
                            parse_stun_binding_response(&buf[..raw_len], Some(tx)).ok()
                        });
                        drop(txs);
                        if let Some(mapped) = matched {
                            let _ = stun_resp_tx.try_send(mapped);
                        }
                        continue;
                    }

                    let pkt_slice: &[u8] = match unwrapped_owned {
                        Some(ref v) => v.as_slice(),
                        None => &buf[..raw_len],
                    };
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
                            send_udp_or_turn(&udp_socket, &self.turn_mgr, peer, &echo).await;
                        }
                        UdpChannel::HandshakePlain => {
                            self.handle_handshake_plain(
                                &pkt_slice[UDP_HEADER_LEN..len],
                                peer,
                                &udp_socket,
                                &mut pending_sessions,
                            )
                            .await;
                        }
                        _ => {
                            // Route to active session first
                            if let Some(ref sess) = active_session {
                                if sess.session_id == hdr.session_id {
                                    let disconnect_requested = self
                                        .handle_active_udp_packet(sess, pkt_slice, peer, &udp_socket)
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
        udp_socket: &UdpSocket,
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
            .find(|p| p.peer == peer && p.client_eph_b64 == client_hello.ephemeral_pubkey_b64)
        {
            send_udp_or_turn(udp_socket, &self.turn_mgr, peer, &existing.cached_server_hello_pkt)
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
                send_udp_or_turn(udp_socket, &self.turn_mgr, peer, &pkt).await;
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
        send_udp_or_turn(udp_socket, &self.turn_mgr, peer, &pkt).await;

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
                session_id,
                client_id: client_hello.client_id,
                client_name: client_hello.client_name,
                platform: client_hello.platform,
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
        udp_socket: &UdpSocket,
        pending_sessions: &mut HashMap<u32, PendingSession>,
        rate_limiter: &mut AuthRateLimiter,
        clip_tx: mpsc::Sender<(u32, String)>,
    ) -> Option<Arc<ActiveSession>> {
        let pend = pending_sessions.get_mut(&session_id)?;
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

        let mut promoted_info: Option<(Option<String>, Vec<lumadesk_capture::DisplayTarget>)> = None;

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
            };
            if let Ok(p) = encode_control_payload(ControlMsgType::AuthResponse, &resp) {
                pend.arq_control.queue_message(&p);
            }
            promoted_info = Some((issued_token, displays));
            break;
        }

        flush_pending_arq(pend, udp_socket, &self.turn_mgr).await;

        let (_, displays) = promoted_info?;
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

        self.store.update_telemetry(|t| {
            t.connected = true;
            t.client_name = Some(pend.client_name.clone());
            t.client_addr = Some(peer.ip().to_string());
        });

        let active_display_rect = Arc::new(Mutex::new(
            displays.first().map(|d| d.rect).unwrap_or_default(),
        ));
        let (input_tx, mut input_rx) = mpsc::channel::<InputTaskCmd>(512);
        {
            let rect_ref = active_display_rect.clone();
            tokio::spawn(async move {
                let mut injector = InputInjector::new(*rect_ref.lock().unwrap());
                while let Some(cmd) = input_rx.recv().await {
                    match cmd {
                        InputTaskCmd::Events(events) => {
                            let rect = *rect_ref.lock().unwrap();
                            injector.set_display_rect(rect);
                            injector.apply_events(&events);
                        }
                        InputTaskCmd::ReleaseAll => {
                            injector.release_all();
                        }
                    }
                }
                injector.release_all();
            });
        }

        let clip_stop = Arc::new(AtomicBool::new(false));
        let last_remote_clip = Arc::new(Mutex::new(String::new()));
        {
            let stop_c = clip_stop.clone();
            let last_rc = last_remote_clip.clone();
            tokio::spawn(async move {
                let mut last_local = get_clipboard_text().unwrap_or_default();
                while !stop_c.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    if let Some(cur) = get_clipboard_text() {
                        if !cur.is_empty() && cur != last_local {
                            last_local = cur.clone();
                            if *last_rc.lock().unwrap() != cur {
                                let _ = clip_tx.try_send((session_id, cur));
                            }
                        }
                    }
                }
            });
        }

        Some(Arc::new(ActiveSession {
            session_id,
            client_id: pend.client_id,
            client_name: pend.client_name,
            cipher: pend.cipher,
            client_addr: Mutex::new(peer),
            tx_seq: pend.tx_seq,
            replay_windows: Mutex::new(pend.replay_windows),
            arq_control: Mutex::new(pend.arq_control),
            arq_file: Mutex::new(ArqStreamEngine::new(STREAM_FILE)),
            arq_terminal: Mutex::new(ArqStreamEngine::new(STREAM_TERMINAL)),
            keyframe_requested: AtomicBool::new(false),
            rfi_invalidate_ts: AtomicU64::new(0),
            last_stream_req: Mutex::new(None),
            loss_pct_x100: AtomicU32::new(0),
            delay_grad_x100: AtomicU32::new(0),
            cursor_seq: AtomicU32::new(1),
            last_rx_unix_ms: AtomicU64::new(now_ms()),
            input_idle_released: AtomicBool::new(false),
            input_tx,
            recent_shards: Mutex::new(RecentShardsCache::new()),
            active_display_rect,
            stream_worker: Mutex::new(None),
            file_manager: Mutex::new(FileTransferManager::new()),
            terminals: Mutex::new(HashMap::new()),
            clip_stop,
            last_remote_clip,
        }))
    }

    /// Processes an encrypted UDP datagram belonging to the active session.
    /// Returns `true` if the client requested clean Disconnect.
    async fn handle_active_udp_packet(
        &self,
        sess: &Arc<ActiveSession>,
        datagram: &[u8],
        peer: SocketAddr,
        udp_socket: &Arc<UdpSocket>,
    ) -> bool {
        let Ok((hdr, pt)) = open_udp_packet(&sess.cipher, DIRECTION_C2S, datagram) else {
            return false;
        };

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

        sess.last_rx_unix_ms.store(now_ms(), Ordering::Relaxed);
        sess.input_idle_released.store(false, Ordering::Relaxed);
        {
            let mut addr = sess.client_addr.lock().unwrap();
            if *addr != peer {
                info!("Client NAT rebinding detected: {} -> {}", *addr, peer);
                *addr = peer;
            }
        }

        match hdr.channel {
            UdpChannel::ReliableControl => {
                let Ok(arq) = ArqPacket::decode(&pt) else {
                    return false;
                };
                let msgs = match arq.stream_id {
                    STREAM_CONTROL => sess.arq_control.lock().unwrap().on_receive(arq),
                    STREAM_FILE => sess.arq_file.lock().unwrap().on_receive(arq),
                    STREAM_TERMINAL => sess.arq_terminal.lock().unwrap().on_receive(arq),
                    _ => Vec::new(),
                };

                let mut disconnect = false;
                for raw in msgs {
                    if self.dispatch_control_msg(sess, &raw, udp_socket).await {
                        disconnect = true;
                        break;
                    }
                }
                flush_active_arq(sess, udp_socket, &self.turn_mgr).await;
                return disconnect;
            }
            UdpChannel::Input => {
                if self.store.state().settings.allow_input_control {
                    if let Ok(events) = decode_input_batch(&pt) {
                        let _ = sess.input_tx.try_send(InputTaskCmd::Events(events));
                    }
                }
            }
            UdpChannel::NackBitmap => {
                if let Ok(nack) = NackBitmapPacket::decode(&pt) {
                    let missing = sess.recent_shards.lock().unwrap().find_missing(&nack);
                    if missing.is_empty() {
                        // Frame already evicted from 12-frame cache -> trigger NVENC RFI if supported
                        let fallback_ts = now_us().saturating_sub(35_000);
                        sess.rfi_invalidate_ts.store(fallback_ts, Ordering::Relaxed);
                    } else {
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
                                send_udp_or_turn(udp_socket, &self.turn_mgr, peer, &sealed).await;
                            }
                        }
                    }
                }
            }
            UdpChannel::KeyframeReq => {
                sess.keyframe_requested.store(true, Ordering::Relaxed);
            }
            UdpChannel::UdpPing => {
                let seq = sess.tx_seq.next(UdpChannel::UdpPong);
                if let Ok(pong) = seal_udp_packet(
                    &sess.cipher,
                    DIRECTION_S2C,
                    sess.session_id,
                    UdpChannel::UdpPong,
                    seq,
                    &pt,
                ) {
                    send_udp_or_turn(udp_socket, &self.turn_mgr, peer, &pong).await;
                }
            }
            _ => {}
        }

        false
    }

    async fn dispatch_control_msg(
        &self,
        sess: &Arc<ActiveSession>,
        raw: &[u8],
        udp_socket: &Arc<UdpSocket>,
    ) -> bool {
        let Ok((mtype, mbody)) = decode_control_payload(raw) else {
            return false;
        };
        match mtype {
            ControlMsgType::StartStream => {
                if let Ok(req) = serde_json::from_slice::<StartStreamRequest>(mbody) {
                    *sess.last_stream_req.lock().unwrap() = Some(req.clone());
                    if let Some(mut prev) = sess.stream_worker.lock().unwrap().take() {
                        prev.stop();
                    }
                    match start_stream_pipeline(
                        req,
                        self.store.clone(),
                        sess.clone(),
                        udp_socket.clone(),
                        self.turn_mgr.clone(),
                    ) {
                        Ok((started, worker, rect)) => {
                            *sess.active_display_rect.lock().unwrap() = rect;
                            *sess.stream_worker.lock().unwrap() = Some(worker);
                            if let Ok(p) =
                                encode_control_payload(ControlMsgType::StreamStarted, &started)
                            {
                                sess.arq_control.lock().unwrap().queue_message(&p);
                            }
                        }
                        Err(e) => {
                            error!("start_stream_pipeline failed: {e:#}");
                        }
                    }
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
                            if let Some(d) = upd.display_index { new_req.display_index = d; }
                            if let Some(br) = upd.bitrate_kbps { new_req.bitrate_kbps = br; }
                            if let Some(f) = upd.fps { new_req.fps = f; }
                            if let Some(w) = upd.width { new_req.width = w; }
                            if let Some(h) = upd.height { new_req.height = h; }
                            if let Some(c) = upd.codec { new_req.codec = c; }
                            if let Some(hdr) = upd.hdr10 { new_req.hdr10 = hdr; }
                            if let Some(y444) = upd.yuv444 { new_req.yuv444 = y444; }
                            *sess.last_stream_req.lock().unwrap() = Some(new_req.clone());
                            if let Some(mut prev) = sess.stream_worker.lock().unwrap().take() {
                                prev.stop();
                            }
                            match start_stream_pipeline(
                                new_req,
                                self.store.clone(),
                                sess.clone(),
                                udp_socket.clone(),
                                self.turn_mgr.clone(),
                            ) {
                                Ok((started, worker, rect)) => {
                                    *sess.active_display_rect.lock().unwrap() = rect;
                                    *sess.stream_worker.lock().unwrap() = Some(worker);
                                    if let Ok(p) = encode_control_payload(
                                        ControlMsgType::StreamStarted,
                                        &started,
                                    ) {
                                        sess.arq_control.lock().unwrap().queue_message(&p);
                                    }
                                }
                                Err(e) => error!("stream reconfigure restart failed: {e:#}"),
                            }
                        }
                    } else if let Some(ref worker) = *sess.stream_worker.lock().unwrap() {
                        if let Some(br) = upd.bitrate_kbps {
                            worker.target_bitrate_kbps.store(br, Ordering::Relaxed);
                        }
                        if let Some(fps) = upd.fps {
                            worker
                                .target_fps
                                .store(fps.clamp(15, 144), Ordering::Relaxed);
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
            ControlMsgType::StatsReport => {
                if let Ok(st) = serde_json::from_slice::<StatsReport>(mbody) {
                    sess.loss_pct_x100
                        .store((st.loss_pct.max(0.0) * 100.0) as u32, Ordering::Relaxed);
                    sess.delay_grad_x100.store(
                        (st.delay_gradient_ms.max(0.0) * 100.0) as u32,
                        Ordering::Relaxed,
                    );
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
                if self.store.state().settings.allow_input_control {
                    if let Ok(events) = serde_json::from_slice::<Vec<InputEvent>>(mbody) {
                        let _ = sess.input_tx.try_send(InputTaskCmd::Events(events));
                    }
                }
            }
            ControlMsgType::LockScreen => {
                info!("Client '{}' requested workstation lock", sess.client_name);
                let _ = lock_workstation();
            }
            ControlMsgType::ThumbnailRequest => {
                if let Ok((jpeg, w, h)) = capture_desktop_thumbnail_jpeg(480, 270, 72) {
                    let resp = ThumbnailResponse {
                        jpeg_b64: base64::engine::general_purpose::STANDARD.encode(jpeg),
                        width: w,
                        height: h,
                    };
                    if let Ok(p) = encode_control_payload(ControlMsgType::ThumbnailResponse, &resp)
                    {
                        sess.arq_control.lock().unwrap().queue_message(&p);
                    }
                }
            }
            ControlMsgType::PowerAction => {
                if let Ok(pa) = serde_json::from_slice::<PowerActionMsg>(mbody) {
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
                if let Ok(pm) = serde_json::from_slice::<PrivacyModeMsg>(mbody) {
                    let mut st = self.store.state().settings;
                    st.privacy_mode = pm.mode.clone();
                    self.store.update_settings(st);
                    apply_privacy_mode(&pm.mode);
                }
            }
            ControlMsgType::AudioControlUpdate => {
                if let Ok(ac) = serde_json::from_slice::<AudioControlMsg>(mbody) {
                    let mut st = self.store.state().settings;
                    if let Some(stream_audio) = ac.stream_audio {
                        st.audio_enabled = stream_audio;
                    }
                    if let Some(mute_host) = ac.mute_host {
                        st.host_mute_enabled = mute_host;
                        if mute_host {
                            if let Err(e) = lumadesk_audio::mute::enable_host_mute() {
                                warn!("Host mute enable failed: {e}");
                            }
                        } else {
                            lumadesk_audio::mute::restore_original_audio_endpoint();
                        }
                    }
                    self.store.update_settings(st);
                }
            }
            ControlMsgType::SendCtrlAltDel => {
                if !send_sas_via_service_pipe() {
                    let notice = lumadesk_proto::control::HostNoticeMsg {
                        code: "ERR_NO_SVC".to_string(),
                        message: "发送 Ctrl+Alt+Del 需要安装 LumaDesk 系统服务（lumadesk-svc --install）".to_string(),
                    };
                    if let Ok(p) = encode_control_payload(ControlMsgType::HostNotice, &notice) {
                        sess.arq_control.lock().unwrap().queue_message(&p);
                    }
                }
            }
            ControlMsgType::FileListReq => {
                if self.store.state().settings.allow_file_transfer {
                    if let Ok(req) = serde_json::from_slice::<FileListReq>(mbody) {
                        let resp = list_directory(&req.path);
                        if let Ok(p) = encode_control_payload(ControlMsgType::FileListResp, &resp) {
                            sess.arq_file.lock().unwrap().queue_message(&p);
                        }
                    }
                }
            }
            ControlMsgType::FileDownloadReq => {
                if self.store.state().settings.allow_file_transfer {
                    if let Ok(req) = serde_json::from_slice::<FileDownloadReq>(mbody) {
                        match FileTransferManager::prepare_download(&req) {
                            Ok((chunks, done)) => {
                                let mut arq = sess.arq_file.lock().unwrap();
                                for ch in chunks {
                                    if let Ok(p) = encode_control_payload(ControlMsgType::FileChunk, &ch) {
                                        arq.queue_message(&p);
                                    }
                                }
                                if let Ok(p) = encode_control_payload(ControlMsgType::FileComplete, &done) {
                                    arq.queue_message(&p);
                                }
                            }
                            Err(e) => {
                                let fail = FileCompleteMsg {
                                    transfer_id: req.transfer_id,
                                    total_size: 0,
                                    sha256_hex: String::new(),
                                    ok: false,
                                    error: Some(format!("下载失败: {e}")),
                                };
                                if let Ok(p) = encode_control_payload(ControlMsgType::FileComplete, &fail) {
                                    sess.arq_file.lock().unwrap().queue_message(&p);
                                }
                            }
                        }
                    }
                }
            }
            ControlMsgType::FileUploadInit => {
                if self.store.state().settings.allow_file_transfer {
                    if let Ok(init) = serde_json::from_slice::<FileUploadInit>(mbody) {
                        let def_dir = self.store.state().settings.file_save_dir;
                        let _ = sess.file_manager.lock().unwrap().init_upload(&init, &def_dir);
                    }
                }
            }
            ControlMsgType::FileChunk => {
                if self.store.state().settings.allow_file_transfer {
                    if let Ok(chunk) = serde_json::from_slice::<FileChunkMsg>(mbody) {
                        let _ = sess.file_manager.lock().unwrap().write_upload_chunk(&chunk);
                    }
                }
            }
            ControlMsgType::FileComplete => {
                if self.store.state().settings.allow_file_transfer {
                    if let Ok(done) = serde_json::from_slice::<FileCompleteMsg>(mbody) {
                        let res = sess.file_manager.lock().unwrap().finalize_upload(&done);
                        if let Ok(p) = encode_control_payload(ControlMsgType::FileComplete, &res) {
                            sess.arq_file.lock().unwrap().queue_message(&p);
                        }
                    }
                }
            }
            ControlMsgType::TerminalOpen => {
                if self.store.state().settings.allow_terminal {
                    if let Ok(req) = serde_json::from_slice::<TerminalOpenMsg>(mbody) {
                        let sess_weak = Arc::downgrade(sess);
                        if let Ok(term) = RemoteTerminalSession::spawn(
                            req.term_id,
                            req.shell.as_deref(),
                            move |tid, bytes| {
                                if let Some(s) = sess_weak.upgrade() {
                                    let msg = TerminalDataMsg {
                                        term_id: tid,
                                        data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                                    };
                                    if let Ok(p) = encode_control_payload(ControlMsgType::TerminalData, &msg) {
                                        s.arq_terminal.lock().unwrap().queue_message(&p);
                                    }
                                }
                            },
                        ) {
                            sess.terminals.lock().unwrap().insert(req.term_id, term);
                        }
                    }
                }
            }
            ControlMsgType::TerminalData => {
                if self.store.state().settings.allow_terminal {
                    if let Ok(td) = serde_json::from_slice::<TerminalDataMsg>(mbody) {
                        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&td.data_b64) {
                            if let Some(term) = sess.terminals.lock().unwrap().get(&td.term_id) {
                                let _ = term.write_input(&raw);
                            }
                        }
                    }
                }
            }
            ControlMsgType::TerminalClose => {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(mbody) {
                    if let Some(tid) = v.get("term_id").and_then(|x| x.as_u64()) {
                        if let Some(mut term) = sess.terminals.lock().unwrap().remove(&(tid as u32)) {
                            term.close();
                        }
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

    async fn teardown_session(
        &self,
        sess: Arc<ActiveSession>,
        udp_socket: &UdpSocket,
        notify_client: bool,
    ) {
        if notify_client {
            if let Ok(p) =
                encode_control_payload(ControlMsgType::Disconnect, &serde_json::json!({}))
            {
                sess.arq_control.lock().unwrap().queue_message(&p);
                flush_active_arq(&sess, udp_socket, &self.turn_mgr).await;
            }
        }
        sess.clip_stop.store(true, Ordering::Relaxed);
        let _ = sess.input_tx.try_send(InputTaskCmd::ReleaseAll);
        for (_, mut term) in sess.terminals.lock().unwrap().drain() {
            term.close();
        }
        if let Some(mut worker) = sess.stream_worker.lock().unwrap().take() {
            worker.stop();
        }
        // Always clear privacy curtain & restore physical audio + allow display sleep on disconnect
        disable_privacy_curtain();
        lumadesk_audio::mute::restore_original_audio_endpoint();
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
    }

    fn host_capabilities(&self, settings: &crate::state::HostSettings) -> HostCapabilities {
        let nv_caps = lumadesk_encode::nvenc_native::probe_native_nvenc_capabilities();
        HostCapabilities {
            codecs: vec!["hevc".to_string(), "h264".to_string()],
            audio_codecs: vec!["opus".to_string(), "pcm".to_string(), "adpcm".to_string()],
            max_fps: settings.max_fps,
            gpu_name: self.gpu_name.clone(),
            supports_nvenc_zero_copy: nv_caps.is_available(),
            supports_hdr10: nv_caps.supports_hdr10(),
            supports_yuv444: nv_caps.supports_yuv444(),
            supports_hardware_cursor: true,
        }
    }
}

async fn send_udp_or_turn(
    udp_socket: &UdpSocket,
    turn_mgr: &TurnRelayManager,
    peer: SocketAddr,
    payload: &[u8],
) {
    if let Some((turn_srv, wrapped)) = turn_mgr.wrap_outbound_if_relayed(peer, payload) {
        let _ = send_normalized(udp_socket, turn_srv, &wrapped).await;
    } else {
        let _ = send_normalized(udp_socket, peer, payload).await;
    }
}

async fn flush_pending_arq(
    pend: &mut PendingSession,
    udp_socket: &UdpSocket,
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
            send_udp_or_turn(udp_socket, turn_mgr, pend.peer, &sealed).await;
        }
    }
}

async fn flush_active_arq(
    sess: &ActiveSession,
    udp_socket: &UdpSocket,
    turn_mgr: &TurnRelayManager,
) {
    let now = Instant::now();
    let peer = *sess.client_addr.lock().unwrap();
    let mut to_send = Vec::new();
    to_send.extend(sess.arq_control.lock().unwrap().poll_transmit(now));
    to_send.extend(sess.arq_file.lock().unwrap().poll_transmit(now));
    to_send.extend(sess.arq_terminal.lock().unwrap().poll_transmit(now));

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
            send_udp_or_turn(udp_socket, turn_mgr, peer, &sealed).await;
        }
    }
}

struct StreamPipelineHandle {
    stop_flag: Arc<AtomicBool>,
    target_bitrate_kbps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_capturer: Option<AudioCapturer>,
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
    }
}

impl Drop for StreamPipelineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct VideoInitMeta {
    encoder_name: String,
    codec: String,
    hdr10: bool,
    yuv444: bool,
    full_range: bool,
}

fn start_stream_pipeline(
    req: StartStreamRequest,
    store: HostStateStore,
    sess: Arc<ActiveSession>,
    udp_socket: Arc<UdpSocket>,
    turn_mgr: TurnRelayManager,
) -> Result<(StreamStartedResponse, StreamPipelineHandle, lumadesk_capture::RECT)> {
    // Keep display awake while remote streaming is active (prevents idle black screen)
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
    let st_settings = store.state().settings;
    if st_settings.privacy_mode != "off" {
        apply_privacy_mode(&st_settings.privacy_mode);
    }
    if st_settings.host_mute_enabled {
        let _ = lumadesk_audio::mute::enable_host_mute();
    }
    let displays = enumerate_displays()?;
    let target = displays
        .iter()
        .find(|d| d.info.index == req.display_index)
        .or_else(|| displays.first())
        .ok_or_else(|| anyhow!("no display available"))?
        .clone();

    let src_w = target.info.width;
    let src_h = target.info.height;
    let out_w = if req.width == 0 {
        src_w
    } else {
        req.width.min(src_w)
    } & !1;
    let out_h = if req.height == 0 {
        src_h
    } else {
        req.height.min(src_h)
    } & !1;
    let fps = req.fps.clamp(15, store.state().settings.max_fps.max(30));
    let bitrate_kbps = req.bitrate_kbps.clamp(1500, 120_000);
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
    }) | (if req.hdr10 { VIDEO_FLAG_HDR10 } else { 0 })
        | (if req.yuv444 { VIDEO_FLAG_YUV444 } else { 0 });

    let stop_flag = Arc::new(AtomicBool::new(false));
    let target_bitrate = Arc::new(AtomicU32::new(bitrate_kbps));
    let target_fps = Arc::new(AtomicU32::new(fps));

    enum OutboundUdpJob {
        Single(Vec<u8>),
        PacedBatch(Vec<Vec<u8>>),
    }

    // Stage 1 (B4 Fix): Dedicated high-resolution OS sender thread replacing `tokio::time::sleep(160us)`.
    // Eliminates Windows 1..15.6ms async timer jitter on large IDR keyframes.
    let (pkt_tx, pkt_rx) = std::sync::mpsc::sync_channel::<OutboundUdpJob>(512);
    {
        let sock = udp_socket.clone();
        let s_ref = sess.clone();
        let pacer_stop = stop_flag.clone();
        let pacer_turn = turn_mgr.clone();
        std::thread::Builder::new()
            .name("strata-udp-pacer".to_string())
            .spawn(move || {
                let send_now = |pkt: &[u8], peer: SocketAddr| {
                    if let Some((turn_srv, wrapped)) = pacer_turn.wrap_outbound_if_relayed(peer, pkt) {
                        if let Err(e) = try_send_normalized(&sock, turn_srv, &wrapped) {
                            if e.kind() == std::io::ErrorKind::WouldBlock {
                                std::thread::yield_now();
                                let _ = try_send_normalized(&sock, turn_srv, &wrapped);
                            }
                        }
                    } else if let Err(e) = try_send_normalized(&sock, peer, pkt) {
                        if e.kind() == std::io::ErrorKind::WouldBlock {
                            std::thread::yield_now();
                            let _ = try_send_normalized(&sock, peer, pkt);
                        }
                    }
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

                while !pacer_stop.load(Ordering::Relaxed) {
                    let Ok(job) = pkt_rx.recv_timeout(Duration::from_millis(50)) else {
                        continue;
                    };
                    let peer = *s_ref.client_addr.lock().unwrap();
                    match job {
                        OutboundUdpJob::Single(pkt) => send_now(&pkt, peer),
                        OutboundUdpJob::PacedBatch(batch) => {
                            let total = batch.len();
                            let chunk_sz = if total > 24 { 4 } else { total.max(1) };
                            // Spread large IDR bursts cleanly across ~2ms with <0.05ms precision
                            let pace_us = if total > 64 {
                                120u64
                            } else if total > 24 {
                                70u64
                            } else {
                                0u64
                            };
                            for (idx, pkt) in batch.into_iter().enumerate() {
                                send_now(&pkt, peer);
                                if pace_us > 0 && (idx + 1) % chunk_sz == 0 && idx + 1 < total {
                                    spin_wait_us(pace_us);
                                }
                            }
                        }
                    }
                }
            })
            .ok();
    }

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

    let audio_capturer = if audio_codec_str != "none" {
        let a_tx = pkt_tx.clone();
        let a_sess = sess.clone();
        let a_store = store.clone();
        let mode = audio_codec_str.clone();
        let mut audio_frame_id = 0u32;
        match AudioCapturer::start(move |pcm_samples| {
            if !a_store.state().settings.audio_enabled {
                return;
            }
            let mut emit_audio = |codec: AudioCodecId, sample_count: u16, data: Vec<u8>| {
                audio_frame_id = audio_frame_id.wrapping_add(1);
                let pkt = AudioPacket {
                    frame_id: audio_frame_id,
                    timestamp_us: now_us(),
                    codec,
                    channels: TARGET_CHANNELS,
                    sample_rate: TARGET_SAMPLE_RATE,
                    sample_count,
                    data,
                };
                let seq = a_sess.tx_seq.next(UdpChannel::Audio);
                if let Ok(sealed) = seal_udp_packet(
                    &a_sess.cipher,
                    DIRECTION_S2C,
                    a_sess.session_id,
                    UdpChannel::Audio,
                    seq,
                    &pkt.encode(),
                ) {
                    let _ = a_tx.try_send(OutboundUdpJob::Single(sealed));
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
    let v_tx = pkt_tx;
    let disp_idx = target.info.index;
    let full_range = req.full_range_sdr;
    let nv_caps = lumadesk_encode::nvenc_native::probe_native_nvenc_capabilities();
    let req_yuv444 = (req.yuv444 || st_settings.true_color_444) && nv_caps.supports_yuv444();
    let req_hdr10 = (req.hdr10 || st_settings.hdr_enabled)
        && !req_yuv444
        && codec_id == VideoCodecId::Hevc
        && nv_caps.supports_hdr10();
    let hw_cursor = req.hardware_cursor && store.state().settings.hardware_cursor;

    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<VideoInitMeta, String>>(1);

    let video_thread = std::thread::Builder::new()
        .name("lumadesk-video".to_string())
        .spawn(move || {
            let send_single = |pkt: Vec<u8>| {
                let _ = v_tx.try_send(OutboundUdpJob::Single(pkt));
            };
            let send_batch = |batch: Vec<Vec<u8>>| {
                let _ = v_tx.try_send(OutboundUdpJob::PacedBatch(batch));
            };
            if let Err(e) = run_video_pipeline(
                disp_idx,
                codec_id,
                out_w,
                out_h,
                req.width,
                req.height,
                fec_enabled,
                full_range,
                req_hdr10,
                req_yuv444,
                hw_cursor,
                extra_flags,
                v_stop,
                v_br,
                v_fps,
                v_store,
                v_sess,
                &send_single,
                &send_batch,
                Some(init_tx),
            ) {
                error!("Video pipeline stopped with error: {e:#}");
            }
        })?;

    let meta = init_rx
        .recv_timeout(Duration::from_secs(6))
        .map_err(|_| anyhow!("video pipeline init timeout"))?
        .map_err(|msg| anyhow!(msg))?;

    let started = StreamStartedResponse {
        width: out_w,
        height: out_h,
        fps,
        codec: meta.codec,
        audio_codec: audio_codec_str,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
        encoder_name: meta.encoder_name,
        full_range: meta.full_range,
        hdr10: meta.hdr10,
        yuv444: meta.yuv444,
    };

    let handle = StreamPipelineHandle {
        stop_flag,
        target_bitrate_kbps: target_bitrate,
        target_fps,
        video_thread: Some(video_thread),
        audio_capturer,
    };

    Ok((started, handle, target.rect))
}

#[allow(clippy::too_many_arguments)]
fn run_video_pipeline<F1, F2>(
    display_index: u32,
    mut codec_id: VideoCodecId,
    mut out_w: u32,
    mut out_h: u32,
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
    store: HostStateStore,
    sess: Arc<ActiveSession>,
    send_single: &F1,
    send_batch: &F2,
    init_tx: Option<std::sync::mpsc::SyncSender<Result<VideoInitMeta, String>>>,
) -> Result<()>
where
    F1: Fn(Vec<u8>),
    F2: Fn(Vec<Vec<u8>>),
{
    let mut capturer = match ScreenCapturer::new(display_index) {
        Ok(c) => c,
        Err(e) => {
            if let Some(tx) = init_tx {
                let _ = tx.send(Err(format!("{e:#}")));
            }
            return Err(e);
        }
    };
    let init_fps = target_fps.load(Ordering::Relaxed);
    let init_br = target_bitrate.load(Ordering::Relaxed);

    let build_encoder = |cap: &ScreenCapturer,
                         cid: &mut VideoCodecId,
                         ow: u32,
                         oh: u32,
                         br: u32,
                         fps: u32|
     -> Result<VideoEncoder> {
        let make_cfg = |codec: VideoCodecId| EncoderConfig {
            codec,
            src_width: cap.target.info.width,
            src_height: cap.target.info.height,
            out_width: ow,
            out_height: oh,
            fps,
            bitrate_kbps: br,
            full_range,
            hdr10,
            yuv444,
        };
        match VideoEncoder::new(make_cfg(*cid), Some(&cap.device), Some(&cap.context)) {
            Ok(enc) => Ok(enc),
            Err(e) if *cid == VideoCodecId::Hevc => {
                warn!("HEVC encoder init failed ({e}), automatically falling back to H.264");
                *cid = VideoCodecId::H264;
                VideoEncoder::new(make_cfg(*cid), Some(&cap.device), Some(&cap.context))
            }
            Err(e) => Err(e),
        }
    };

    let mut encoder = match build_encoder(&capturer, &mut codec_id, out_w, out_h, init_br, init_fps) {
        Ok(enc) => enc,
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
        let _ = tx.send(Ok(VideoInitMeta {
            encoder_name: encoder.encoder_name.clone(),
            codec: codec_str,
            hdr10: encoder.is_hdr10,
            yuv444: encoder.is_yuv444,
            full_range: full_range && !encoder.is_hdr10,
        }));
    }

    let mut frame_id = 0u32;
    let mut last_applied_br = init_br;
    let mut gcc = GccRateController::new(init_br);
    let mut frame_timer = HighResFrameTimer::new();
    let mut stat_window_start = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_bytes = 0usize;
    let mut stat_encode_ms_sum = 0.0f64;
    let mut cpu_bgra_fallback = Vec::new();
    let mut cpu_nv12_fallback = Vec::new();
    let mut last_frame_sent = Instant::now();

    encoder.force_keyframe();

    while !stop_flag.load(Ordering::Relaxed) {
        let cur_fps = target_fps.load(Ordering::Relaxed).clamp(15, 144);
        let frame_interval = Duration::from_micros(1_000_000 / cur_fps as u64);

        let requested_br = target_bitrate.load(Ordering::Relaxed);
        let loss_pct = sess.loss_pct_x100.load(Ordering::Relaxed) as f32 / 100.0;
        let delay_grad = sess.delay_grad_x100.load(Ordering::Relaxed) as f32 / 100.0;
        let effective_br = gcc.update(requested_br, loss_pct, delay_grad);

        if effective_br.abs_diff(last_applied_br) >= 500 {
            encoder.set_bitrate_kbps(effective_br);
            last_applied_br = effective_br;
        }

        let need_keyframe = sess.keyframe_requested.swap(false, Ordering::Relaxed);
        if need_keyframe {
            encoder.force_keyframe();
        } else {
            let rfi_ts = sess.rfi_invalidate_ts.swap(0, Ordering::Relaxed);
            if rfi_ts != 0 && !encoder.invalidate_ref_frame(rfi_ts) {
                encoder.force_keyframe();
            }
        }

        let timeout_ms = (frame_interval.as_millis() as u32).clamp(3, 16);
        let tex_opt = match capturer.capture_frame(timeout_ms)? {
            CaptureResult::Frame(t) => Some(t),
            CaptureResult::Timeout => {
                if need_keyframe || last_frame_sent.elapsed() > Duration::from_millis(180) {
                    capturer.last_frame()
                } else {
                    None
                }
            }
            CaptureResult::DeviceLost => {
                warn!("GPU DeviceLost/resolution change detected, rebuilding ScreenCapturer + VideoEncoder cleanly...");
                std::thread::sleep(Duration::from_millis(250));
                if let Ok(new_cap) = ScreenCapturer::new(display_index) {
                    let nw = new_cap.target.info.width;
                    let nh = new_cap.target.info.height;
                    let next_w = if req_w == 0 { nw } else { req_w.min(nw) } & !1;
                    let next_h = if req_h == 0 { nh } else { req_h.min(nh) } & !1;
                    if let Ok(new_enc) =
                        build_encoder(&new_cap, &mut codec_id, next_w, next_h, last_applied_br, cur_fps)
                    {
                        out_w = next_w;
                        out_h = next_h;
                        capturer = new_cap;
                        encoder = new_enc;
                        extra_flags = (if full_range && !encoder.is_hdr10 {
                            VIDEO_FLAG_FULL_RANGE
                        } else {
                            0
                        }) | (if encoder.is_hdr10 { VIDEO_FLAG_HDR10 } else { 0 })
                            | (if encoder.is_yuv444 { VIDEO_FLAG_YUV444 } else { 0 });
                        store.update_telemetry(|t| {
                            t.encoder_name = encoder.encoder_name.clone();
                            t.width = out_w;
                            t.height = out_h;
                        });
                        encoder.force_keyframe();
                        frame_timer.reset();
                    }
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

        if let Some(tex) = tex_opt {
            let t_enc = Instant::now();
            let ts_us = now_us();
            let encoded_frames = match encoder.encode_d3d11_texture(&capturer.context, &tex, ts_us)
            {
                Ok(v) => v,
                Err(_) => {
                    let (w, h) = capturer.copy_to_cpu_bgra(&tex, &mut cpu_bgra_fallback)?;
                    if w == out_w && h == out_h {
                        bgra_to_nv12_cpu(
                            &cpu_bgra_fallback,
                            w as usize,
                            h as usize,
                            &mut cpu_nv12_fallback,
                        );
                        encoder.encode_nv12(&cpu_nv12_fallback, ts_us)?
                    } else {
                        Vec::new()
                    }
                }
            };
            let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

            for ef in encoded_frames {
                frame_id = frame_id.wrapping_add(1);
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
                    fec_enabled,
                    loss_pct,
                )?;
                sess.recent_shards
                    .lock()
                    .unwrap()
                    .insert(frame_id, shards.clone());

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
                send_batch(batch);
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

fn bind_dual_stack_udp(port: u16) -> Result<UdpSocket> {
    if let Ok(sock) = socket2::Socket::new(
        socket2::Domain::IPV6,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    ) {
        let _ = sock.set_only_v6(false);
        let _ = sock.set_reuse_address(true);
        let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
        let _ = sock.set_recv_buffer_size(2 * 1024 * 1024);
        let _ = sock.set_nonblocking(true);
        let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
        if sock.bind(&addr.into()).is_ok() {
            let std_udp: std::net::UdpSocket = sock.into();
            disable_udp_connreset(&std_udp);
            return Ok(UdpSocket::from_std(std_udp)?);
        }
    }
    let std_udp = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    disable_udp_connreset(&std_udp);
    std_udp.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(std_udp)?)
}

fn send_sas_via_service_pipe() -> bool {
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
mod gate3_mtu_tests {
    use super::*;

    #[test]
    fn gate3_all_media_udp_packets_strictly_within_1200_mtu() {
        let key = [0x42u8; 32];
        let cipher = SessionCipher::new(&key);

        // 1. Video shard (large 120KB keyframe -> packetized shards)
        let big_frame = vec![0xABu8; 120_000];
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
            assert!(
                sealed.len() <= 1200,
                "Gate 3 VIOLATION: video shard {} bytes > 1200B MTU",
                sealed.len()
            );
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
