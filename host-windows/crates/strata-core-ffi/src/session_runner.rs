use crate::directory::{
    decode_pubkey_hex, derive_host_assistance_salt, LanPeerInput, ResolvedOfflineEndpoints,
};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use lumadesk_proto::crypto::HostIdentity;
use lumadesk_proto::media::{decode_input_batch, InputEvent, UdpChannel, VideoCodecId};
use lumadesk_proto::signaling::{sanitize_worker_url, DEFAULT_EMQX_WSS_URL};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{GroupHubClient, HubCommand, HubEvent, Role as HubRole};
use strata_core::v5::assist::{connect_assist, AssistConnectConfig, AssistSignaling};
use strata_core::v5::diag::{diagnose_network, TurnStatus, V5DiagReport};
use strata_core::v5::lan::{connect_offline, resolve_manual, ControllerAuth, OfflinePeer};
use strata_core::v5::nat::{
    probe_default_nat, DirectKind, DirectPath, PunchCoordinator, LONG_PUNCH_WINDOW,
};
use strata_core::v5::pacer::MAX_BURST_BYTES;
use strata_core::v5::relay::{
    classify_direct_path_kind, is_lan_socket_addr, is_mesh_socket_addr, is_usb_socket_addr,
    ConnectionPath, HotUpgradeController, MigratingRoute, TransportEvent, TurnNode, TurnProtocol,
    TurnTransportRace,
};
use strata_core::v5::session::{
    CursorShape, Received, ReliableStream, Role as SessionRole, Route, Session, V5Telemetry,
    FULL_RANGE, HDR10, YUV444,
};
use strata_core::v5::signal::{
    Candidates, Mapping, NatProfile, PendingOffer, PunchUpdate, StreamMode, StreamProfile,
    V5Signal,
};
use strata_core::v5::udp::DualUdp;
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc, watch};

pub const EVENT_DEVICES: u32 = 1;
pub const EVENT_STATE: u32 = 2;
pub const EVENT_CONTROL: u32 = 3;
pub const EVENT_TELEMETRY: u32 = 4;
pub const EVENT_CURSOR: u32 = 5;
pub const EVENT_DIAG: u32 = 6;
pub const EVENT_HUB_STATUS: u32 = 7;
pub const EVENT_WORKER_TEST: u32 = 8;
pub const EVENT_GAMEPAD_HAPTICS: u32 = 9;

const DEFAULT_EMQX_URL: &str = DEFAULT_EMQX_WSS_URL;
const MAX_CURSOR_RGBA_BYTES: usize = 256 * 256 * 4;

#[derive(Clone, Copy)]
pub struct FfiCallbacks {
    pub event: Option<extern "C" fn(*mut std::ffi::c_void, u32, *const u8, usize)>,
    pub video:
        Option<extern "C" fn(*mut std::ffi::c_void, *const u8, usize, u32, u8, u64, u32, u32)>,
    pub audio: Option<extern "C" fn(*mut std::ffi::c_void, *const u8, usize)>,
}

#[derive(Clone)]
pub struct CallbackSink {
    callbacks: FfiCallbacks,
    ctx: usize,
    alive: Arc<AtomicBool>,
}

impl CallbackSink {
    pub fn new(callbacks: FfiCallbacks, ctx: *mut std::ffi::c_void, alive: Arc<AtomicBool>) -> Self {
        Self {
            callbacks,
            ctx: ctx as usize,
            alive,
        }
    }

    pub fn emit_event(&self, kind: u32, payload: &[u8]) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Some(cb) = self.callbacks.event {
            cb(self.ctx as *mut std::ffi::c_void, kind, payload.as_ptr(), payload.len());
        }
    }

    pub fn emit_json(&self, kind: u32, value: &Value) {
        if let Ok(bytes) = serde_json::to_vec(value) {
            self.emit_event(kind, &bytes);
        }
    }

    pub fn emit_video(
        &self,
        data: &[u8],
        flags: u32,
        codec: u8,
        pts_us: u64,
        width: u32,
        height: u32,
    ) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Some(cb) = self.callbacks.video {
            cb(
                self.ctx as *mut std::ffi::c_void,
                data.as_ptr(),
                data.len(),
                flags,
                codec,
                pts_us,
                width,
                height,
            );
        }
    }

    pub fn emit_audio(&self, data: &[u8]) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Some(cb) = self.callbacks.audio {
            cb(self.ctx as *mut std::ffi::c_void, data.as_ptr(), data.len());
        }
    }
}

pub(crate) struct AudioReorderBuffer {
    next_seq: Option<u64>,
    pending: std::collections::BTreeMap<u64, (std::time::Instant, Vec<u8>)>,
}

impl AudioReorderBuffer {
    const MAX_REORDER_WAIT: Duration = Duration::from_millis(16);
    const MAX_GAP_SLOTS: u64 = 4;

    pub(crate) fn new() -> Self {
        Self {
            next_seq: None,
            pending: std::collections::BTreeMap::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.next_seq = None;
        self.pending.clear();
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn push(
        &mut self,
        seq: u64,
        opus: Vec<u8>,
        now: std::time::Instant,
        sink: &CallbackSink,
    ) {
        if opus.is_empty() {
            return;
        }
        match self.next_seq {
            None => {
                sink.emit_audio(&opus);
                self.next_seq = Some(seq.saturating_add(1));
            }
            Some(expected) if seq < expected => {
                // Late duplicate or already-concealed slot; drop cleanly.
            }
            Some(expected) if seq == expected => {
                sink.emit_audio(&opus);
                self.next_seq = Some(expected.saturating_add(1));
                self.drain_ready(now, sink);
            }
            Some(expected) => {
                if seq.saturating_sub(expected) > 64 {
                    self.flush_timeout(now, sink);
                    if let Some(cur) = self.next_seq {
                        if seq >= cur.saturating_add(64) {
                            self.pending.clear();
                            sink.emit_audio(&opus);
                            self.next_seq = Some(seq.saturating_add(1));
                            return;
                        }
                    }
                }
                self.pending.entry(seq).or_insert((now, opus));
                self.drain_ready(now, sink);
            }
        }
    }

    pub(crate) fn flush_timeout(&mut self, now: std::time::Instant, sink: &CallbackSink) {
        self.drain_ready(now, sink);
    }

    fn drain_ready(&mut self, now: std::time::Instant, sink: &CallbackSink) {
        loop {
            let Some(expected) = self.next_seq else {
                break;
            };
            if let Some((_, opus)) = self.pending.remove(&expected) {
                sink.emit_audio(&opus);
                self.next_seq = Some(expected.saturating_add(1));
                continue;
            }
            let Some((&first_seq, &(first_at, _))) = self.pending.iter().next() else {
                break;
            };
            if first_seq <= expected {
                self.pending.remove(&first_seq);
                continue;
            }
            if now.saturating_duration_since(first_at) < Self::MAX_REORDER_WAIT {
                break;
            }
            let plc_slots = (first_seq - expected).min(Self::MAX_GAP_SLOTS);
            for _ in 0..plc_slots {
                sink.emit_audio(&[]);
            }
            self.next_seq = Some(first_seq);
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TurnNodeSpec {
    #[serde(default, alias = "url")]
    pub host: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, alias = "password")]
    pub credential: String,
    #[serde(default)]
    pub udp_port: Option<u16>,
    #[serde(default)]
    pub tcp_port: Option<u16>,
    #[serde(default)]
    pub tls_port: Option<u16>,
}

impl TurnNodeSpec {
    pub fn to_node(&self) -> Option<TurnNode> {
        let raw = self.host.trim();
        if raw.is_empty() {
            return None;
        }
        let stripped = raw
            .strip_prefix("turns://")
            .or_else(|| raw.strip_prefix("turn://"))
            .or_else(|| raw.strip_prefix("turns:"))
            .or_else(|| raw.strip_prefix("turn:"))
            .unwrap_or(raw);
        let host_port = stripped.split('?').next().unwrap_or(stripped).trim();
        let (host, explicit_port) = split_host_port(host_port);
        if host.is_empty() {
            return None;
        }
        let mut node =
            TurnNode::standard(host.to_string(), self.username.clone(), self.credential.clone());
        if let Some(p) = explicit_port {
            if raw.starts_with("turns") {
                node.tls_port = p;
            } else {
                node.udp_port = p;
                node.tcp_port = p;
            }
        }
        if let Some(p) = self.udp_port.filter(|&p| p > 0) {
            node.udp_port = p;
        }
        if let Some(p) = self.tcp_port.filter(|&p| p > 0) {
            node.tcp_port = p;
        }
        if let Some(p) = self.tls_port.filter(|&p| p > 0) {
            node.tls_port = p;
        }
        node.valid().then_some(node)
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TurnConfigSpec {
    #[serde(default)]
    pub custom: Option<TurnNodeSpec>,
    #[serde(default)]
    pub cloudflare: Option<TurnNodeSpec>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ConnectOptions {
    #[serde(default)]
    pub mode: String, // "auto" | "lan" | "usb" | "group_wan" | "assist" | "manual_ip"
    #[serde(default)]
    pub stream_mode: String, // "stream" | "headless"
    #[serde(default)]
    pub scene_preset: String, // "balanced" | "office_444" | "game_120hz" | "5g_saver"
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub device_code: String,
    #[serde(default)]
    pub pin: String,
    #[serde(default)]
    pub pin_salt_hex: String,
    #[serde(default)]
    pub manual_endpoint: String,
    #[serde(default)]
    pub ed25519_hex: String,
    #[serde(default)]
    pub group_code: String,
    #[serde(default)]
    pub worker_url: String,
    #[serde(default)]
    pub mqtt_url: String,
    #[serde(default)]
    pub assist_worker_url: String,
    #[serde(default)]
    pub assist_mqtt_url: String,
    #[serde(default)]
    pub local_device_id: String,
    #[serde(default)]
    pub ed25519_seed_b64: String,
    #[serde(default)]
    pub custom_turn: Option<TurnNodeSpec>,
    #[serde(default)]
    pub cloudflare_turn: Option<TurnNodeSpec>,
    #[serde(default)]
    pub prefer_relay: bool,
    #[serde(default)]
    pub lan_peer: Option<LanPeerInput>,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub width: Option<u16>,
    #[serde(default)]
    pub height: Option<u16>,
    #[serde(default)]
    pub fps: Option<u16>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub yuv444: Option<bool>,
    #[serde(default)]
    pub hdr10: Option<bool>,
    #[serde(default)]
    pub full_range: Option<bool>,
    #[serde(default)]
    pub audio_enabled: Option<bool>,
}

#[derive(Debug)]
pub enum SessionCommand {
    InputEvents(Vec<InputEvent>),
    MicOpus(Vec<u8>),
    RequestKeyframe { last_good: Option<u32> },
    ControlJson { stream: ReliableStream, bytes: Vec<u8> },
    NetworkChanged,
    Disconnect,
}

#[derive(Clone, Default)]
pub struct GroupContextSnapshot {
    pub group_code: String,
    pub worker_url: String,
    #[allow(dead_code)]
    pub mqtt_url: String,
    pub local_device_id: String,
    pub identity: Option<HostIdentity>,
    pub pinned_peer: Option<[u8; 32]>,
    pub offline: Option<ResolvedOfflineEndpoints>,
    pub hub_cmd_tx: Option<mpsc::Sender<HubCommand>>,
    pub hub_signal_tx: Option<broadcast::Sender<HubEvent>>,
}

pub enum ActiveTransport {
    Offline {
        udp: Arc<UdpSocket>,
        remote: SocketAddr,
        is_usb: bool,
        buf: Vec<u8>,
    },
    Migrating {
        route: MigratingRoute,
        route_detail: &'static str,
    },
}

impl ActiveTransport {
    async fn send(&self, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Offline { udp, remote, .. } => {
                udp.send_to(&bytes, *remote).await?;
                Ok(())
            }
            Self::Migrating { route, .. } => route.send(bytes).await,
        }
    }

    async fn recv_session(&mut self, session: &mut Session) -> Result<TransportEvent> {
        match self {
            Self::Offline {
                udp,
                remote,
                buf,
                ..
            } => {
                session.set_route(Route::Lan);
                let mut hb_tick = tokio::time::interval(Duration::from_secs(5));
                hb_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = hb_tick.tick() => {
                            if let Some(ping) = session.poll_heartbeat(std::time::Instant::now())? {
                                udp.send_to(&ping, *remote).await?;
                            }
                        }
                        recv = udp.recv_from(buf) => {
                            let (len, from) = recv?;
                            if from != *remote {
                                continue;
                            }
                            let Ok(msg) = session.receive(&buf[..len]) else {
                                continue;
                            };
                            match msg {
                                Received::Realtime(UdpChannel::UdpPing, challenge) => {
                                    if let Ok(pong) = session.reply_heartbeat(&challenge) {
                                        udp.send_to(&pong, *remote).await?;
                                    }
                                }
                                Received::Realtime(UdpChannel::UdpPong, challenge) => {
                                    if let Some(rtt) = session.heartbeat_rtt(&challenge, std::time::Instant::now()) {
                                        return Ok(TransportEvent::RoundTrip(rtt));
                                    }
                                }
                                other => return Ok(TransportEvent::Session(other)),
                            }
                        }
                    }
                }
            }
            Self::Migrating { route, .. } => route.recv_session(session).await,
        }
    }

    fn route_kind(&self) -> &'static str {
        match self {
            Self::Offline { is_usb, .. } => {
                if *is_usb {
                    "usb"
                } else {
                    "lan"
                }
            }
            Self::Migrating { route_detail, .. } => route_detail,
        }
    }

    fn state_name(&self) -> &'static str {
        match self {
            Self::Offline { .. } => "connected_lan",
            Self::Migrating { route, .. } => match route.current_route() {
                Route::Lan => "connected_lan",
                Route::Wan => "connected_p2p",
                Route::Relay => "connected_relay",
            },
        }
    }

    fn route_label_zh(&self) -> &'static str {
        match self.route_kind() {
            "usb" => "USB 直连",
            "lan" => "LAN 直连",
            "ipv6_direct" => "IPv6 直连",
            "ipv4_direct" | "p2p" | "upnp" | "5g_punch" => "P2P 直连",
            "mesh" => "虚拟网直连",
            "turn_udp" => "TURN UDP 中继",
            "turn_tcp" => "TURN TCP 中继",
            "turn_tls" => "TURN TLS 中继",
            _ => "P2P 直连",
        }
    }
}

#[allow(dead_code)]
pub fn direct_kind_label(kind: DirectKind) -> &'static str {
    match kind {
        DirectKind::Lan => "lan",
        DirectKind::Usb => "usb",
        DirectKind::Mesh => "mesh",
        DirectKind::Ipv6 => "ipv6_direct",
        DirectKind::Upnp | DirectKind::Reflexive | DirectKind::Birthday => "p2p",
    }
}

pub fn turn_protocol_label(proto: TurnProtocol) -> &'static str {
    match proto {
        TurnProtocol::Udp => "turn_udp",
        TurnProtocol::Tcp => "turn_tcp",
        TurnProtocol::Tls => "turn_tls",
    }
}

pub fn decode_identity_from_b64(seed_b64: &str) -> HostIdentity {
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(seed_b64.trim()) {
        if let Ok(seed) = <[u8; 32]>::try_from(bytes.as_slice()) {
            return HostIdentity::from_seed(seed);
        }
    }
    HostIdentity::generate()
}

pub fn build_stream_profile(opts: &ConnectOptions) -> StreamProfile {
    let headless = opts.stream_mode.eq_ignore_ascii_case("headless");
    let preset = if opts.scene_preset.is_empty() {
        "balanced"
    } else {
        opts.scene_preset.as_str()
    };
    let (def_codec, def_w, def_h, def_fps, def_bps, def_444, def_hdr, def_full) = match preset {
        "office_444" => ("hevc", 1920, 1080, 60, 18_000, true, false, true),
        "game_120hz" => ("hevc", 1920, 1080, 120, 35_000, false, false, true),
        "5g_saver" => ("h264", 1280, 720, 30, 4_500, false, false, false),
        _ => ("hevc", 1920, 1080, 60, 16_000, false, false, false),
    };
    let codec = if opts.codec.trim().is_empty() {
        def_codec.to_string()
    } else {
        opts.codec.trim().to_ascii_lowercase()
    };

    if headless {
        return StreamProfile {
            codec,
            width: 0,
            height: 0,
            fps: 0,
            bitrate_kbps: 0,
            hdr: false,
            true_color_444: false,
            full_range_sdr: false,
            audio_enabled: false,
            hardware_cursor: false,
            scene_preset: preset.to_string(),
            mode: StreamMode::Headless,
        };
    }

    StreamProfile {
        codec,
        width: opts.width.unwrap_or(def_w),
        height: opts.height.unwrap_or(def_h),
        fps: opts.fps.unwrap_or(def_fps),
        bitrate_kbps: opts.bitrate_kbps.unwrap_or(def_bps),
        hdr: opts.hdr10.unwrap_or(def_hdr),
        true_color_444: opts.yuv444.unwrap_or(def_444),
        full_range_sdr: opts.full_range.unwrap_or(def_full),
        audio_enabled: opts.audio_enabled.unwrap_or(true),
        hardware_cursor: true,
        scene_preset: preset.to_string(),
        mode: StreamMode::Stream,
    }
}

pub fn parse_input_json(bytes: &[u8]) -> Result<Vec<InputEvent>> {
    if let Ok(events) = serde_json::from_slice::<Vec<InputEvent>>(bytes) {
        return Ok(events);
    }
    #[derive(Deserialize)]
    struct Wrapper {
        events: Vec<InputEvent>,
    }
    if let Ok(w) = serde_json::from_slice::<Wrapper>(bytes) {
        return Ok(w.events);
    }
    if let Ok(events) = decode_input_batch(bytes) {
        return Ok(events);
    }
    Err(anyhow!("invalid input payload"))
}

pub fn encode_cursor_pos_event(
    visible: bool,
    shape_id: u32,
    x_norm: u16,
    y_norm: u16,
    cursor_seq: u32,
) -> [u8; 14] {
    let mut out = [0u8; 14];
    out[0] = 0x01;
    out[1] = if visible && shape_id != 0 { 1 } else { 0 };
    out[2..6].copy_from_slice(&shape_id.to_le_bytes());
    out[6..8].copy_from_slice(&x_norm.to_le_bytes());
    out[8..10].copy_from_slice(&y_norm.to_le_bytes());
    out[10..14].copy_from_slice(&cursor_seq.to_le_bytes());
    out
}

pub fn decompress_cursor_rgba(shape: &CursorShape) -> Option<Vec<u8>> {
    let expected = usize::from(shape.width) * usize::from(shape.height) * 4;
    if shape.id == 0
        || shape.width == 0
        || shape.height == 0
        || expected == 0
        || expected > MAX_CURSOR_RGBA_BYTES
        || shape.rgba_deflate.is_empty()
    {
        return None;
    }
    let limit = expected as u64 + 1;
    let try_raw = {
        let mut d = DeflateDecoder::new(&shape.rgba_deflate[..]).take(limit);
        let mut out = Vec::with_capacity(expected);
        d.read_to_end(&mut out).ok().filter(|_| out.len() == expected).map(|_| out)
    };
    if try_raw.is_some() {
        return try_raw;
    }
    let mut z = ZlibDecoder::new(&shape.rgba_deflate[..]).take(limit);
    let mut out = Vec::with_capacity(expected);
    z.read_to_end(&mut out)
        .ok()
        .filter(|_| out.len() == expected)
        .map(|_| out)
}

pub fn encode_cursor_shape_event(shape: &CursorShape, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + rgba.len());
    out.push(0x02);
    out.extend_from_slice(&shape.id.to_le_bytes());
    out.extend_from_slice(&shape.width.to_le_bytes());
    out.extend_from_slice(&shape.height.to_le_bytes());
    out.extend_from_slice(&shape.hotspot_x.to_le_bytes());
    out.extend_from_slice(&shape.hotspot_y.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

pub fn build_diag_json(report: &V5DiagReport) -> Value {
    let nat_mapping = match report.nat_profile.map(|p| p.mapping) {
        Some(Mapping::Cone) => "cone",
        Some(Mapping::Symmetric) => "symmetric",
        None => "unknown",
    };
    let cands = report.inventory.as_ref().map(|inv| inv.candidates(0));
    let clat_detected = report.inventory.as_ref().is_some_and(|inv| {
        inv.local.iter().any(|i| matches!(i.ip, IpAddr::V4(v4) if v4.octets()[..3] == [192, 0, 0]))
    });
    let stun_json: Vec<Value> = report
        .stun
        .iter()
        .map(|s| {
            json!({
                "server": s.server,
                "ok": s.mapped.is_some(),
                "mapped": s.mapped.map(|a| a.to_string()),
                "rtt_ms": s.rtt.map(|d| d.as_secs_f64() * 1000.0),
            })
        })
        .collect();
    let format_turn = |st: &Option<TurnStatus>| {
        st.as_ref().map(|t| {
            let protos: Vec<Value> = t
                .protocols
                .iter()
                .map(|(p, m)| {
                    json!({
                        "protocol": turn_protocol_label(*p),
                        "ok": m.is_some(),
                        "rtt_ms": m.map(|v| v.rtt.as_secs_f64() * 1000.0),
                        "loss_pct": m.map(|v| v.loss_pct()),
                    })
                })
                .collect();
            json!({ "host": t.host, "protocols": protos })
        })
    };

    json!({
        "summary_zh": report.summary_zh(),
        "nat_mapping": nat_mapping,
        "port_stride": report.nat_profile.and_then(|p| p.port_stride),
        "ipv6_ready": cands.as_ref().is_some_and(|c| !c.global_v6.is_empty()),
        "usb_detected": cands.as_ref().is_some_and(|c| !c.usb_v4.is_empty()),
        "lan_ipv4": cands.as_ref().map(|c| c.lan_v4.iter().map(|a| a.ip().to_string()).collect::<Vec<_>>()).unwrap_or_default(),
        "ipv6_globals": cands.as_ref().map(|c| c.global_v6.iter().map(|a| a.ip().to_string()).collect::<Vec<_>>()).unwrap_or_default(),
        "clat_detected": clat_detected,
        "proxy_detected": report.inventory.as_ref().is_some_and(|inv| inv.tun_proxy),
        "udp_rcvbuf_bytes": report.socket_buffers.map(|(v4, _)| v4.receive_actual),
        "udp_sndbuf_bytes": report.socket_buffers.map(|(v4, _)| v4.send_actual),
        "stun": stun_json,
        "custom_turn": format_turn(&report.custom_turn),
        "cloudflare_turn": format_turn(&report.cloudflare_turn),
        "recommendations_zh": report.recommendations_zh,
    })
}

pub fn telemetry_json(
    t: &V5Telemetry,
    transport: &ActiveTransport,
    upgrading: bool,
    last_codec_flags: u32,
) -> Value {
    let codec = match (t.codec, last_codec_flags) {
        (Some(VideoCodecId::Hevc), flags) if flags & u32::from(HDR10) != 0 => {
            "hevc_10bit_hdr"
        }
        (Some(VideoCodecId::Hevc), flags) if flags & u32::from(YUV444) != 0 => {
            "hevc_444"
        }
        (Some(VideoCodecId::Hevc), _) => "hevc",
        (Some(VideoCodecId::H264), flags) if flags & u32::from(YUV444) != 0 => {
            "h264_444"
        }
        (Some(VideoCodecId::H264), _) => "h264",
        (None, _) => "none",
    };
    let resolution = match (t.width, t.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => format!("{w}x{h}"),
        _ => String::new(),
    };
    let route_raw = match t.route {
        Route::Lan => "local",
        Route::Wan => "srflx",
        Route::Relay => "relay",
    };
    json!({
        "route": transport.route_label_zh(),
        "route_kind": transport.route_kind(),
        "route_raw": route_raw,
        "rtt_ms": t.rtt_ms,
        "jitter_ms": t.jitter_ms,
        "fps": t.fps,
        "bitrate_kbps": t.bitrate_kbps,
        "loss_pct": t.loss_pct,
        "fec_recovered": t.fec_recovered,
        "nack_retransmits": t.nack_sent,
        "rfi_sent": t.rfi_sent,
        "codec": codec,
        "resolution": resolution,
        "upgrading": upgrading,
    })
}

pub(crate) struct EstablishedSession {
    pub(crate) session: Session,
    pub(crate) peer_addresses: Vec<SocketAddr>,
    pub(crate) transport: ActiveTransport,
    pub(crate) session_id: [u8; 16],
    pub(crate) upgrade_rx: Option<watch::Receiver<Option<DirectPath>>>,
    pub(crate) _upgrade_job: Option<AbortGuard>,
    pub(crate) _hub_guard: Option<AbortGuard>,
}

pub(crate) struct AbortGuard(pub(crate) tokio::task::JoinHandle<()>);
impl Drop for AbortGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn run_v5_session(
    opts: ConnectOptions,
    group_ctx: GroupContextSnapshot,
    mut cmd_rx: mpsc::Receiver<SessionCommand>,
    sink: CallbackSink,
) {
    let outcome = run_v5_session_inner(&opts, &group_ctx, &mut cmd_rx, &sink).await;
    let reason = match outcome {
        Ok(msg) => msg,
        Err(e) => format!("{e:#}"),
    };
    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": "disconnected",
            "route": "disconnected",
            "detail": reason,
            "mode": if opts.stream_mode.eq_ignore_ascii_case("headless") { "headless" } else { "stream" },
        }),
    );
}

pub(crate) struct PendingUpgradeGate<T> {
    pub upgrading: bool,
    pub route_drain_seen: bool,
    pub switched: bool,
    pub pending_path: Option<T>,
    pub drain_deadline: Option<std::time::Instant>,
}

impl<T> Default for PendingUpgradeGate<T> {
    fn default() -> Self {
        Self {
            upgrading: false,
            route_drain_seen: false,
            switched: false,
            pending_path: None,
            drain_deadline: None,
        }
    }
}

impl<T> PendingUpgradeGate<T> {
    pub fn on_path_ready(&mut self, path: T, now: std::time::Instant, grace: Duration) -> Option<T> {
        if self.switched {
            return None;
        }
        self.upgrading = true;
        if self.route_drain_seen {
            self.switched = true;
            self.pending_path = None;
            self.drain_deadline = None;
            self.upgrading = false;
            return Some(path);
        }
        self.pending_path = Some(path);
        self.drain_deadline = Some(now + grace);
        None
    }

    pub fn on_route_drain(&mut self) -> Option<T> {
        self.route_drain_seen = true;
        if self.switched {
            return None;
        }
        if let Some(path) = self.pending_path.take() {
            self.switched = true;
            self.drain_deadline = None;
            self.upgrading = false;
            return Some(path);
        }
        self.upgrading = true;
        None
    }

    pub fn poll_deadline(&mut self, now: std::time::Instant) -> Option<T> {
        if self.switched || !self.drain_deadline.is_some_and(|d| now >= d) {
            return None;
        }
        self.drain_deadline = None;
        if let Some(path) = self.pending_path.take() {
            self.switched = true;
            self.upgrading = false;
            return Some(path);
        }
        None
    }
}

pub(crate) fn is_peer_silent_timed_out(
    last_peer_rx: std::time::Instant,
    now: std::time::Instant,
    limit: Duration,
) -> bool {
    now.saturating_duration_since(last_peer_rx) >= limit
}

const PEER_SILENCE_TIMEOUT: Duration = Duration::from_secs(15);
const RECOVERY_BACKOFFS_MS: [u64; 2] = [450, 900];

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum CancelReason {
    Disconnected,
    ChannelClosed,
}

impl CancelReason {
    fn message(self) -> &'static str {
        match self {
            Self::Disconnected => "已主动断开",
            Self::ChannelClosed => "连接已释放",
        }
    }
}

#[derive(Debug)]
pub(crate) enum RecoveryOutcome<T> {
    Connected(T),
    Cancelled(CancelReason),
}

pub(crate) async fn wait_for_cancel(cmd_rx: &mut mpsc::Receiver<SessionCommand>) -> CancelReason {
    loop {
        match cmd_rx.recv().await {
            Some(SessionCommand::Disconnect) => return CancelReason::Disconnected,
            None => return CancelReason::ChannelClosed,
            Some(_) => {}
        }
    }
}

pub(crate) async fn recover_with_backoff<T, F, Fut>(
    cmd_rx: &mut mpsc::Receiver<SessionCommand>,
    mut attempt_fn: F,
) -> Result<RecoveryOutcome<T>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut last_err = None;
    for attempt in 0..=RECOVERY_BACKOFFS_MS.len() {
        if attempt > 0 {
            let delay = Duration::from_millis(RECOVERY_BACKOFFS_MS[attempt - 1]);
            tokio::select! {
                biased;
                cancel = wait_for_cancel(cmd_rx) => {
                    return Ok(RecoveryOutcome::Cancelled(cancel));
                }
                _ = tokio::time::sleep(delay) => {}
            }
        }
        let res = tokio::select! {
            biased;
            cancel = wait_for_cancel(cmd_rx) => {
                return Ok(RecoveryOutcome::Cancelled(cancel));
            }
            res = attempt_fn() => res,
        };
        match res {
            Ok(val) => return Ok(RecoveryOutcome::Connected(val)),
            Err(err) => {
                eprintln!("v5 network recovery attempt {} failed: {err:#}", attempt + 1);
                last_err = Some(err);
            }
        }
    }
    Err(last_err.expect("at least one recovery attempt ran"))
}

async fn run_v5_session_inner(
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
    cmd_rx: &mut mpsc::Receiver<SessionCommand>,
    sink: &CallbackSink,
) -> Result<String> {
    let profile = build_stream_profile(opts);
    let mut est = tokio::select! {
        biased;
        cancel = wait_for_cancel(cmd_rx) => return Ok(cancel.message().into()),
        res = establish_session(opts, group_ctx, &profile, sink, false) => res?,
    };
    let mut last_codec_flags = 0u32;
    let mut upgrade_gate: PendingUpgradeGate<DirectPath> = PendingUpgradeGate::default();
    let mut last_peer_rx = std::time::Instant::now();
    let mut audio_reorder = AudioReorderBuffer::new();

    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": est.transport.state_name(),
            "route": est.transport.route_kind(),
            "session_id": hex::encode(est.session_id),
            "peer_id": if !opts.peer_id.is_empty() { opts.peer_id.as_str() } else { opts.device_code.as_str() },
            "mode": if profile.mode == StreamMode::Headless { "headless" } else { "stream" },
            "width": profile.width,
            "height": profile.height,
            "fps": profile.fps,
            "codec": profile.codec,
        }),
    );

    if let Ok(req) = serde_json::to_vec(&json!({"type": "sources"})) {
        est.session.queue_reliable(ReliableStream::Control, &req);
    }

    loop {
        let now_std = std::time::Instant::now();
        audio_reorder.flush_timeout(now_std, sink);
        if let Some(direct) = upgrade_gate.poll_deadline(now_std) {
            switch_to_direct(&mut est, direct, &mut upgrade_gate.upgrading, sink);
            audio_reorder.reset();
        }
        let observed_rx = last_peer_rx.max(est.session.last_rx_at());
        if is_peer_silent_timed_out(observed_rx, now_std, PEER_SILENCE_TIMEOUT) {
            anyhow::bail!("与电脑的连接已中断（超时无响应）");
        }
        let rt_out = est.session.poll_runtime(now_std, MAX_BURST_BYTES, MAX_BURST_BYTES)?;
        for pkt in rt_out.datagrams {
            let _ = est.transport.send(pkt.bytes).await;
        }
        if let Some(telem) = rt_out.telemetry {
            sink.emit_json(
                EVENT_TELEMETRY,
                &telemetry_json(&telem, &est.transport, upgrade_gate.upgrading, last_codec_flags),
            );
        }

        let mut next_wake = est.session.next_runtime_deadline().min(observed_rx + PEER_SILENCE_TIMEOUT);
        if let Some(drain_due) = upgrade_gate.drain_deadline {
            next_wake = next_wake.min(drain_due);
        }
        if audio_reorder.has_pending() {
            next_wake = next_wake.min(now_std + Duration::from_millis(5));
        }
        let deadline = tokio::time::Instant::from_std(next_wake);

        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    send_disconnect_ctrl(&mut est).await;
                    return Ok("连接已释放".into());
                };
                match cmd {
                    SessionCommand::Disconnect => {
                        send_disconnect_ctrl(&mut est).await;
                        return Ok("已主动断开".into());
                    }
                    SessionCommand::InputEvents(events) => {
                        if !events.is_empty() {
                            for chunk in events.chunks(64) {
                                if let Ok(pkt) = est.session.send_input(chunk) {
                                    let _ = est.transport.send(pkt).await;
                                }
                            }
                        }
                    }
                    SessionCommand::MicOpus(opus) => {
                        if !opus.is_empty() {
                            if let Ok(pkt) = est.session.send_microphone(&opus) {
                                let _ = est.transport.send(pkt).await;
                            }
                        }
                    }
                    SessionCommand::RequestKeyframe { last_good } => {
                        let mut payload = b"R5".to_vec();
                        if let Some(id) = last_good {
                            payload.extend_from_slice(&id.to_le_bytes());
                        }
                        if let Ok(pkt) = est.session.send_realtime(UdpChannel::KeyframeReq, &payload) {
                            let _ = est.transport.send(pkt).await;
                        }
                        if last_good.is_none() {
                            if let Ok(b) = serde_json::to_vec(&json!({"type": "keyframe"})) {
                                est.session.queue_reliable(ReliableStream::Control, &b);
                            }
                        }
                    }
                    SessionCommand::ControlJson { stream, bytes } => {
                        est.session.queue_reliable(stream, &bytes);
                    }
                    SessionCommand::NetworkChanged => {
                        emit_state(&est.transport, "reconnecting", Some("网络变更，正在校验通道"), sink);
                        let roamed = tokio::select! {
                            biased;
                            cancel = wait_for_cancel(cmd_rx) => {
                                return Ok(cancel.message().into());
                            }
                            res = try_network_roam(&mut est, opts, group_ctx) => {
                                res.unwrap_or(false)
                            }
                        };
                        if roamed {
                            audio_reorder.reset();
                        } else {
                            if let Some(tx) = &group_ctx.hub_cmd_tx {
                                let _ = tx.try_send(HubCommand::Reconnect);
                            }
                            let mut recovery_opts = opts.clone();
                            if matches!(opts.mode.trim().to_ascii_lowercase().as_str(), "lan" | "usb")
                                && !non_empty(&opts.group_code, &group_ctx.group_code).is_empty()
                            {
                                if recovery_opts.peer_id.is_empty() {
                                    if let Some(peer) = build_offline_endpoints(opts, group_ctx) {
                                        recovery_opts.peer_id = peer.device_id;
                                    }
                                }
                                if !recovery_opts.peer_id.is_empty() {
                                    recovery_opts.mode = "auto".into();
                                }
                            }
                            est = match recover_with_backoff(cmd_rx, || {
                                establish_session(&recovery_opts, group_ctx, &profile, sink, true)
                            })
                            .await?
                            {
                                RecoveryOutcome::Connected(replacement) => replacement,
                                RecoveryOutcome::Cancelled(reason) => {
                                    return Ok(reason.message().into());
                                }
                            };
                            last_codec_flags = 0;
                            est.session.queue_reliable(ReliableStream::Control, br#"{"type":"sources"}"#);
                        }
                        audio_reorder.reset();
                        upgrade_gate = PendingUpgradeGate::default();
                        last_peer_rx = std::time::Instant::now();
                        est.session.queue_reliable(ReliableStream::Control, br#"{"type":"keyframe"}"#);
                        emit_state(&est.transport, est.transport.state_name(), None, sink);
                    }
                }
            }
            ev = est.transport.recv_session(&mut est.session) => {
                match ev {
                    Ok(TransportEvent::RoundTrip(rtt)) => {
                        last_peer_rx = std::time::Instant::now().max(est.session.last_rx_at());
                        est.session.record_rtt(rtt);
                    }
                    Ok(TransportEvent::Session(received)) => {
                        last_peer_rx = std::time::Instant::now().max(est.session.last_rx_at());
                        match received {
                            Received::Video(frame) => {
                                let f = u32::from(frame.metadata.flags);
                                last_codec_flags =
                                    f & u32::from(FULL_RANGE | HDR10 | YUV444);
                                sink.emit_video(
                                    &frame.bytes,
                                    f,
                                    frame.metadata.codec as u8,
                                    frame.metadata.pts_us,
                                    u32::from(frame.metadata.width),
                                    u32::from(frame.metadata.height),
                                );
                            }
                            Received::Audio(frames) => {
                                let rx_now = std::time::Instant::now();
                                for f in frames {
                                    audio_reorder.push(f.sequence, f.opus, rx_now, sink);
                                }
                            }
                            Received::Cursor(pos) => {
                                let pkt = encode_cursor_pos_event(
                                    pos.shape_id != 0,
                                    pos.shape_id,
                                    pos.x_norm,
                                    pos.y_norm,
                                    pos.cursor_seq,
                                );
                                sink.emit_event(EVENT_CURSOR, &pkt);
                            }
                            Received::CursorShape(shape) => {
                                if let Some(rgba) = decompress_cursor_rgba(&shape) {
                                    let pkt = encode_cursor_shape_event(&shape, &rgba);
                                    sink.emit_event(EVENT_CURSOR, &pkt);
                                }
                            }
                            Received::Reliable(ReliableStream::Control | ReliableStream::Bulk, msgs) => {
                                for raw in msgs {
                                    let mut taken_over_reason: Option<String> = None;
                                    if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                                        match val.get("type").and_then(|v| v.as_str()) {
                                            Some("route_drain") => {
                                                if let Some(sid) = val.get("session_id") {
                                                    if let Ok(reply) = serde_json::to_vec(&json!({
                                                        "type": "route_drained",
                                                        "session_id": sid,
                                                    })) {
                                                        est.session.queue_reliable(ReliableStream::Control, &reply);
                                                        if let Ok(flush_out) = est.session.poll_runtime(
                                                            std::time::Instant::now(),
                                                            MAX_BURST_BYTES,
                                                            0,
                                                        ) {
                                                            for pkt in flush_out.datagrams {
                                                                let _ = est.transport.send(pkt.bytes).await;
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Some(direct) = upgrade_gate.on_route_drain() {
                                                    switch_to_direct(
                                                        &mut est,
                                                        direct,
                                                        &mut upgrade_gate.upgrading,
                                                        sink,
                                                    );
                                                    audio_reorder.reset();
                                                } else if upgrade_gate.upgrading {
                                                    emit_state(&est.transport, "upgrading_direct", None, sink);
                                                }
                                            }
                                            Some("session_taken_over") => {
                                                taken_over_reason = Some(
                                                    val.get("reason")
                                                        .and_then(|v| v.as_str())
                                                        .filter(|s| !s.is_empty())
                                                        .unwrap_or("连接已被设备空间内其他设备接管")
                                                        .to_string(),
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                    sink.emit_event(EVENT_CONTROL, &raw);
                                    if let Some(reason) = taken_over_reason {
                                        return Ok(reason);
                                    }
                                }
                            }
                            Received::Realtime(UdpChannel::SessionClose, payload) => {
                                if payload == b"taken_over" {
                                    let msg = serde_json::to_vec(&json!({
                                        "type": "session_taken_over",
                                        "reason": "连接已被设备空间内其他设备接管",
                                    }))
                                    .unwrap_or_default();
                                    if !msg.is_empty() {
                                        sink.emit_event(EVENT_CONTROL, &msg);
                                    }
                                    return Ok("连接已被设备空间内其他设备接管".into());
                                }
                                return Ok("电脑端已结束远程控制".into());
                            }
                            Received::Realtime(UdpChannel::GamepadHaptics, payload) => {
                                if payload.len() >= 2 {
                                    sink.emit_json(
                                        EVENT_GAMEPAD_HAPTICS,
                                        &json!({
                                            "large_motor": payload[0],
                                            "small_motor": payload[1],
                                        }),
                                    );
                                }
                            }
                            Received::Realtime(_, _) | Received::Pending | Received::Input(_) | Received::Rfi(_) => {}
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            changed = async {
                if let Some(rx) = est.upgrade_rx.as_mut() {
                    rx.changed().await
                } else {
                    std::future::pending().await
                }
            }, if !upgrade_gate.switched && est.upgrade_rx.is_some() => {
                if changed.is_ok() {
                    let path = est.upgrade_rx.as_ref().and_then(|rx| rx.borrow().clone());
                    if let Some(direct) = path {
                        if let Some(ready) = upgrade_gate.on_path_ready(
                            direct,
                            std::time::Instant::now(),
                            Duration::from_millis(800),
                        ) {
                            switch_to_direct(&mut est, ready, &mut upgrade_gate.upgrading, sink);
                            audio_reorder.reset();
                        } else if upgrade_gate.upgrading {
                            emit_state(&est.transport, "upgrading_direct", None, sink);
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

fn switch_to_direct(
    est: &mut EstablishedSession,
    direct: DirectPath,
    upgrading: &mut bool,
    sink: &CallbackSink,
) {
    let detail = classify_direct_path_kind(direct.kind, direct.remote_addr);
    if let ActiveTransport::Migrating { route, route_detail } = &mut est.transport {
        route.switch(direct);
        let _ = route.release_drained_relay();
        est.session.set_route(route.current_route());
        *route_detail = detail;
    }
    *upgrading = false;
    emit_state(&est.transport, est.transport.state_name(), None, sink);
}

fn direct_peer_addresses(candidates: &Candidates) -> Vec<SocketAddr> {
    candidates.lan_v4.iter().chain(&candidates.usb_v4)
        .chain(&candidates.upnp_v4).chain(&candidates.srflx_v4)
        .copied().map(SocketAddr::V4)
        .chain(candidates.global_v6.iter().copied().map(SocketAddr::V6))
        .chain(candidates.mesh_ips.iter().copied())
        .take(24)
        .collect()
}

pub(crate) async fn try_network_roam(
    est: &mut EstablishedSession,
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
) -> Result<bool> {
    let mut peers = est.peer_addresses.clone();
    match &est.transport {
        ActiveTransport::Offline { remote, .. } => peers.push(*remote),
        ActiveTransport::Migrating { route, .. } => {
            if let Some(path) = route.direct_path() {
                peers.push(path.remote_addr);
            }
        }
    }
    if let Some(offline) = build_offline_endpoints(opts, group_ctx) {
        peers.extend(offline.addrs);
    }
    peers.sort_unstable();
    peers.dedup();
    if peers.is_empty() {
        return Ok(false);
    }

    let udp = Arc::new(DualUdp::bind(0)?);
    let challenge = lumadesk_proto::crypto::random_bytes::<16>();
    let ping1 = est.session.send_realtime(UdpChannel::UdpPing, &challenge)?;
    let ping2 = est.session.send_realtime(UdpChannel::UdpPing, &challenge)?;
    let sent_at = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_millis(600), async {
        let mut probes = tokio::task::JoinSet::new();
        for &peer in &peers {
            let udp = udp.clone();
            let ping = ping1.clone();
            probes.spawn(async move {
                let _ = udp.send_to(&ping, peer).await;
            });
        }
        let second_wave = tokio::time::sleep(Duration::from_millis(180));
        tokio::pin!(second_wave);
        let mut second_sent = false;
        let mut buf = [0; 1500];
        loop {
            tokio::select! {
                _ = &mut second_wave, if !second_sent => {
                    second_sent = true;
                    for &peer in &peers {
                        let udp = udp.clone();
                        let ping = ping2.clone();
                        probes.spawn(async move {
                            let _ = udp.send_to(&ping, peer).await;
                        });
                    }
                }
                recv = udp.recv_from(&mut buf) => {
                    let (count, peer) = recv?;
                    if peers.contains(&peer)
                        && lumadesk_proto::media::UdpEnvelopeHeader::from_bytes(&buf[..count])
                            .is_ok_and(|header| header.channel == UdpChannel::UdpPong)
                        && matches!(
                            est.session.receive(&buf[..count]),
                            Ok(Received::Realtime(UdpChannel::UdpPong, echo)) if echo == challenge
                        )
                    {
                        return Ok::<_, std::io::Error>(peer);
                    }
                }
            }
        }
    })
    .await;
    let Ok(result) = result else {
        return Ok(false);
    };
    let peer = result?;
    let kind = if is_lan_socket_addr(peer) {
        DirectKind::Lan
    } else if peer.is_ipv6() {
        DirectKind::Ipv6
    } else {
        DirectKind::Reflexive
    };
    let route = MigratingRoute::direct(DirectPath::rebound(udp, peer, kind));
    est.session.set_route(route.current_route());
    est.session.record_rtt(sent_at.elapsed());
    est.transport = ActiveTransport::Migrating {
        route,
        route_detail: classify_direct_path_kind(kind, peer),
    };
    est.upgrade_rx = None;
    est._upgrade_job = None;
    Ok(true)
}

async fn send_disconnect_ctrl(est: &mut EstablishedSession) {
    if let Ok(bytes) = serde_json::to_vec(&json!({"type": "disconnect"})) {
        est.session.queue_reliable(ReliableStream::Control, &bytes);
        if let Ok(out) = est.session.poll_runtime(std::time::Instant::now(), MAX_BURST_BYTES, 0) {
            for pkt in out.datagrams {
                let _ = est.transport.send(pkt.bytes).await;
            }
        }
    }
}

fn emit_state(transport: &ActiveTransport, state: &str, detail: Option<&str>, sink: &CallbackSink) {
    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": state,
            "route": transport.route_kind(),
            "detail": detail,
        }),
    );
}

async fn establish_session(
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
    profile: &StreamProfile,
    sink: &CallbackSink,
    recovering: bool,
) -> Result<EstablishedSession> {
    let identity = if !opts.ed25519_seed_b64.trim().is_empty() {
        decode_identity_from_b64(&opts.ed25519_seed_b64)
    } else if let Some(id) = &group_ctx.identity {
        id.clone()
    } else {
        HostIdentity::generate()
    };
    let local_id = if !opts.local_device_id.trim().is_empty() {
        opts.local_device_id.clone()
    } else if !group_ctx.local_device_id.is_empty() {
        group_ctx.local_device_id.clone()
    } else {
        identity.fingerprint()
    };

    let mode = opts.mode.trim().to_ascii_lowercase();
    let offline_target = build_offline_endpoints(opts, group_ctx);
    if mode == "assist"
        || (mode.is_empty()
            && !opts.device_code.trim().is_empty()
            && !opts.pin.trim().is_empty()
            && opts.manual_endpoint.trim().is_empty()
            && opts.peer_id.trim().is_empty())
    {
        // Temporary pairing QR may include local LAN candidates alongside 9-digit assist code:
        // try local LAN/USB first (short 1s budget) so same-LAN connects instantaneously without
        // touching the user's Device Space, then seamlessly fall back to 9-digit WAN assist.
        if let Some(ep) = &offline_target {
            if let Some(pinned) = ep.pinned_peer {
                let local_addrs: Vec<SocketAddr> = ep
                    .addrs
                    .iter()
                    .copied()
                    .filter(|a| is_lan_socket_addr(*a) || is_usb_socket_addr(*a) || is_mesh_socket_addr(*a))
                    .take(3)
                    .collect();
                if !local_addrs.is_empty() && !opts.pin.trim().is_empty() {
                    let auth_cfg = OfflineAuthConfig {
                        secret: None,
                        pin: &opts.pin,
                        pin_salt_hex: &opts.pin_salt_hex,
                        device_code: &ep.device_code,
                        is_usb: ep.is_usb,
                    };
                    if let Ok(est) = connect_offline_candidates(
                        &local_addrs,
                        &local_id,
                        &ep.device_id,
                        pinned,
                        &identity,
                        profile,
                        auth_cfg,
                        sink,
                        Some(Duration::from_millis(900)),
                    )
                    .await
                    {
                        return Ok(est);
                    }
                }
            }
        }
        return connect_mode_assist(opts, &local_id, &identity, profile, sink).await;
    }

    if mode == "manual_ip" || !opts.manual_endpoint.trim().is_empty() {
        return connect_mode_manual(opts, group_ctx, &local_id, &identity, profile, sink).await;
    }

    let try_offline_first = matches!(mode.as_str(), "lan" | "usb" | "auto" | "");
    let group_code = non_empty(&opts.group_code, &group_ctx.group_code);
    let secret = if !group_code.is_empty() {
        Some(GroupSecret::from_code(&group_code)?)
    } else {
        None
    };

    if try_offline_first {
        if let Some(ep) = offline_target {
            if let Some(pinned) = ep.pinned_peer {
                let auth_group = secret.as_ref();
                let auth_cfg = OfflineAuthConfig {
                    secret: auth_group,
                    pin: &opts.pin,
                    pin_salt_hex: &opts.pin_salt_hex,
                    device_code: &ep.device_code,
                    is_usb: ep.is_usb,
                };
                let local_attempt = connect_offline_candidates(
                    &ep.addrs,
                    &local_id,
                    &ep.device_id,
                    pinned,
                    &identity,
                    profile,
                    auth_cfg,
                    sink,
                    None,
                );
                // Complete at most one handshake at a time. Racing handshakes
                // for the same device can preempt the route that already won.
                let res = if recovering {
                    match tokio::time::timeout(Duration::from_millis(350), local_attempt).await {
                        Ok(result) => result,
                        Err(error) => Err(error.into()),
                    }
                } else {
                    local_attempt.await
                };
                match res {
                    Ok(est) => return Ok(est),
                    Err(e) if mode == "lan" || mode == "usb" || secret.is_none() => {
                        return Err(e);
                    }
                    Err(_) => {}
                }
            } else if mode == "lan" || mode == "usb" {
                anyhow::bail!("离线直连需要设备指纹密钥（请先通过组名片或扫码获取设备公钥）");
            }
        } else if mode == "lan" || mode == "usb" {
            anyhow::bail!("未发现目标设备的局域网或 USB 地址");
        }
    }

    let secret = secret.ok_or_else(|| anyhow!("请先加入设备空间，或使用远程协助/局域网直连"))?;
    connect_mode_group_wan(
        opts,
        group_ctx,
        &secret,
        &local_id,
        &identity,
        profile,
        sink,
        recovering,
    )
    .await
}

async fn connect_mode_assist(
    opts: &ConnectOptions,
    local_id: &str,
    identity: &HostIdentity,
    profile: &StreamProfile,
    sink: &CallbackSink,
) -> Result<EstablishedSession> {
    let code = opts.device_code.trim().to_string();
    let pin = opts.pin.trim().to_string();
    sink.emit_json(
        EVENT_STATE,
        &json!({ "state": "punching_5g", "route": "p2p", "detail": "正在连接远程协助房间并建立 P2P 直连" }),
    );
    let signaling = select_assist_signaling(opts);
    let sanitized_id: String = local_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
        .take(64)
        .collect();
    let controller_id = if sanitized_id.is_empty() {
        identity.fingerprint()
    } else {
        sanitized_id
    };
    let conn = connect_assist(AssistConnectConfig {
        device_code: code,
        pin: pin.into(),
        controller_id,
        identity: identity.clone(),
        signaling,
        stream_profile: profile.clone(),
        local_turn: opts.custom_turn.as_ref().and_then(TurnNodeSpec::to_node),
        cloudflare_turn: opts.cloudflare_turn.as_ref().and_then(TurnNodeSpec::to_node),
        stun_servers: None,
        stun_timeout: Duration::from_millis(600),
        offer_timeout: Duration::from_secs(15),
        upnp_candidates: Vec::new(),
        network_inventory: None,
    })
    .await?;

    Ok(EstablishedSession {
        session: conn.session,
        peer_addresses: direct_peer_addresses(&conn.peer_candidates),
        transport: ActiveTransport::Migrating {
            route_detail: conn
                .route
                .direct_path()
                .map(|dp| classify_direct_path_kind(dp.kind, dp.remote_addr))
                .unwrap_or("turn_udp"),
            route: conn.route,
        },
        session_id: [0u8; 16],
        upgrade_rx: Some(conn.upgrade_rx),
        _upgrade_job: None,
        _hub_guard: None,
    })
}

async fn connect_mode_manual(
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
    local_id: &str,
    identity: &HostIdentity,
    profile: &StreamProfile,
    sink: &CallbackSink,
) -> Result<EstablishedSession> {
    let endpoint = opts.manual_endpoint.trim();
    sink.emit_json(
        EVENT_STATE,
        &json!({ "state": "connecting_lan", "route": "lan", "detail": format!("正在直连 {endpoint}") }),
    );
    let addrs = resolve_manual(endpoint)
        .await
        .with_context(|| format!("无法解析地址: {endpoint}"))?;
    let pinned = (!opts.ed25519_hex.trim().is_empty())
        .then(|| decode_pubkey_hex(&opts.ed25519_hex))
        .flatten()
        .or(group_ctx.pinned_peer)
        .or_else(|| group_ctx.offline.as_ref().and_then(|o| o.pinned_peer))
        .ok_or_else(|| anyhow!("手动 IP 直连需要主机指纹公钥，或设备已在当前设备空间内"))?;
    let group_code = non_empty(&opts.group_code, &group_ctx.group_code);
    let secret = if !group_code.is_empty() && opts.pin.trim().is_empty() {
        Some(GroupSecret::from_code(&group_code)?)
    } else {
        None
    };
    let peer_label = if !opts.device_code.trim().is_empty() {
        opts.device_code.trim().to_string()
    } else {
        opts.peer_id.clone()
    };
    let auth_cfg = OfflineAuthConfig {
        secret: secret.as_ref(),
        pin: &opts.pin,
        pin_salt_hex: &opts.pin_salt_hex,
        device_code: &peer_label,
        is_usb: false,
    };
    connect_offline_candidates(
        &addrs,
        local_id,
        &peer_label,
        pinned,
        identity,
        profile,
        auth_cfg,
        sink,
        None,
    )
    .await
}

struct OfflineAuthConfig<'a> {
    secret: Option<&'a GroupSecret>,
    pin: &'a str,
    pin_salt_hex: &'a str,
    device_code: &'a str,
    is_usb: bool,
}

async fn connect_offline_candidates(
    addrs: &[SocketAddr],
    local_id: &str,
    peer_id: &str,
    pinned_peer: [u8; 32],
    identity: &HostIdentity,
    profile: &StreamProfile,
    cfg: OfflineAuthConfig<'_>,
    sink: &CallbackSink,
    timeout_override: Option<Duration>,
) -> Result<EstablishedSession> {
    let is_usb = cfg.is_usb;
    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": "connecting_lan",
            "route": if is_usb { "usb" } else { "lan" },
            "detail": if is_usb { "正在建立 USB 直连通道" } else { "正在建立局域网直连" },
        }),
    );

    let mut ordered = addrs.to_vec();
    ordered.sort_by_key(|a| match a {
        SocketAddr::V4(v4) if v4.ip().octets()[..2] == [169, 254] => 0,
        SocketAddr::V4(_) => 1,
        SocketAddr::V6(_) => 2,
    });

    let mut last_err = anyhow!("局域网直连超时");
    for remote in ordered.into_iter().take(6) {
        let udp = DualUdp::bind(0)?;
        let sock = udp.socket(remote.is_ipv6());
        let pending = PendingOffer::new(
            identity,
            local_id.to_string(),
            NatProfile {
                mapping: Mapping::Cone,
                port_stride: None,
            },
            Candidates::default(),
            profile.clone(),
        )?;
        let sid = pending.offer().session_id;
        let auth = if let Some(s) = cfg.secret {
            ControllerAuth::Group(s)
        } else if let Some(explicit_salt) = (!cfg.pin_salt_hex.trim().is_empty())
            .then(|| {
                hex::decode(cfg.pin_salt_hex.trim())
                    .ok()
                    .and_then(|b| <[u8; 16]>::try_from(b).ok())
            })
            .flatten()
        {
            ControllerAuth::Pin {
                digits: cfg.pin,
                salt: explicit_salt,
            }
        } else {
            let salt = derive_host_assistance_salt(&pinned_peer, cfg.device_code);
            ControllerAuth::Pin {
                digits: cfg.pin,
                salt,
            }
        };
        let peer = OfflinePeer {
            local_id,
            peer_id,
            pinned_peer,
        };
        let handshake_timeout = timeout_override.unwrap_or_else(|| match &auth {
            ControllerAuth::Pin { .. } => Duration::from_secs(8),
            ControllerAuth::Group(_) => Duration::from_millis(1500),
        });
        let deadline = tokio::time::Instant::now() + handshake_timeout;
        match connect_offline(&sock, remote, &peer, pending, auth, deadline).await {
            Ok(est) => {
                let remote_usb = is_usb || is_usb_socket_addr(est.remote_addr);
                return Ok(EstablishedSession {
                    session: est.session,
                    peer_addresses: addrs.to_vec(),
                    transport: ActiveTransport::Offline {
                        udp: sock,
                        remote: est.remote_addr,
                        is_usb: remote_usb,
                        buf: vec![0u8; 2048],
                    },
                    session_id: sid,
                    upgrade_rx: None,
                    _upgrade_job: None,
                    _hub_guard: None,
                });
            }
            Err(e) => {
                let msg = format!("{e:#}");
                last_err = e;
                if msg.contains("v5 session rejected:") {
                    break;
                }
            }
        }
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn connect_mode_group_wan(
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
    secret: &GroupSecret,
    local_id: &str,
    identity: &HostIdentity,
    profile: &StreamProfile,
    sink: &CallbackSink,
    recovering: bool,
) -> Result<EstablishedSession> {
    let peer_id = opts.peer_id.trim().to_string();
    if peer_id.is_empty() {
        anyhow::bail!("缺少目标设备 ID");
    }
    let pinned_peer = (!opts.ed25519_hex.trim().is_empty())
        .then(|| decode_pubkey_hex(&opts.ed25519_hex))
        .flatten()
        .or(group_ctx.pinned_peer)
        .ok_or_else(|| anyhow!("目标设备缺少身份公钥，请刷新设备名片"))?;

    sink.emit_json(
        EVENT_STATE,
        &json!({ "state": "connecting_p2p", "route": "p2p", "detail": "正在探测 NAT 并收集候选地址" }),
    );

    let udp = Arc::new(DualUdp::bind(0)?);
    let local_port = udp.local_port()?;
    let nat_probe = probe_default_nat(&udp, Duration::from_millis(600)).await;
    let nat_profile = nat_probe.profile.unwrap_or(NatProfile {
        mapping: Mapping::Cone,
        port_stride: None,
    });
    let mut cands = udp.inventory().candidates(local_port);
    for sample in &nat_probe.samples {
        if let SocketAddr::V4(v4) = sample.mapped {
            if !cands.srflx_v4.contains(&v4) {
                cands.srflx_v4.push(v4);
            }
        }
    }

    let pending = PendingOffer::new(
        identity,
        local_id.to_string(),
        nat_profile,
        cands,
        profile.clone(),
    )?;
    let sid = pending.offer().session_id;
    let s_label = hex::encode(sid);

    let opt_worker = sanitize_worker_url(&opts.worker_url);
    let ctx_worker = sanitize_worker_url(&group_ctx.worker_url);
    let endpoint = if !opt_worker.is_empty() {
        opt_worker
    } else {
        ctx_worker.clone()
    };

    enum SignalSource {
        Shared(broadcast::Receiver<HubEvent>),
        Owned(mpsc::Receiver<HubEvent>),
    }

    impl SignalSource {
        async fn recv_until(&mut self, deadline: tokio::time::Instant) -> Result<Option<HubEvent>> {
            loop {
                match self {
                    Self::Shared(rx) => match tokio::time::timeout_at(deadline, rx.recv()).await {
                        Ok(Ok(event)) => return Ok(Some(event)),
                        Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                        Ok(Err(broadcast::error::RecvError::Closed)) => anyhow::bail!("设备空间信令连接已断开"),
                        Err(_) => return Ok(None),
                    },
                    Self::Owned(rx) => match tokio::time::timeout_at(deadline, rx.recv()).await {
                        Ok(Some(event)) => return Ok(Some(event)),
                        Ok(None) => anyhow::bail!("设备空间信令连接已断开"),
                        Err(_) => return Ok(None),
                    },
                }
            }
        }
    }

    let can_reuse_hub = !recovering
        && group_ctx.hub_cmd_tx.is_some()
        && group_ctx.hub_signal_tx.is_some()
        && secret.code().as_str() == group_ctx.group_code.trim()
        && local_id == group_ctx.local_device_id.trim()
        && endpoint == ctx_worker;

    let (cmd_tx, mut signal_source, _hub_guard) = if can_reuse_hub {
        let cmd_tx = group_ctx.hub_cmd_tx.clone().unwrap();
        // Subscribe BEFORE sending SessionOffer so an immediate answer never races past us.
        let rx = group_ctx.hub_signal_tx.as_ref().unwrap().subscribe();
        (cmd_tx, SignalSource::Shared(rx), None)
    } else {
        // Never pass a `/mqtt` URL to `GroupHubClient::new`; pass `""` when no custom Worker is set.
        let hub = GroupHubClient::new(&endpoint, &secret.room_id(), local_id, HubRole::Client)?;
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (ev_tx, ev_rx) = mpsc::channel(128);
        let hub_task = tokio::spawn(async move {
            let _ = hub.run(cmd_rx, ev_tx).await;
        });
        (cmd_tx, SignalSource::Owned(ev_rx), Some(AbortGuard(hub_task)))
    };

    let offer_signal = V5Signal::SessionOffer(pending.offer().clone());
    send_group_signal(&cmd_tx, secret, local_id, &peer_id, &s_label, &offer_signal).await?;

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
        let ev_opt = signal_source.recv_until(step_deadline).await?;
        let Some(ev) = ev_opt else {
            if next_resend < resend_at.len() && tokio::time::Instant::now() < deadline {
                next_resend += 1;
                let _ = send_group_signal(&cmd_tx, secret, local_id, &peer_id, &s_label, &offer_signal).await;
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
            if device_id != peer_id || session_id != s_label {
                continue;
            }
            if let Ok(sig) = open_group_signal(secret, &peer_id, local_id, &s_label, &ciphertext) {
                match sig {
                    V5Signal::SessionAnswer(ans) => break ans,
                    V5Signal::SessionClose(close) => {
                        anyhow::bail!(close.reason);
                    }
                    _ => {}
                }
            }
        }
    };

    if !answer.accepted {
        anyhow::bail!(answer.reject_reason.unwrap_or_else(|| "对端拒绝了连接".into()));
    }
    let punch_token = pending.offer().punch_token;
    let keys = pending.finish(&answer, &pinned_peer)?;
    let punch_auth = keys.punch_authenticator(punch_token);

    let mut race = TurnTransportRace {
        custom: opts.custom_turn.as_ref().and_then(TurnNodeSpec::to_node),
        cloudflare: opts.cloudflare_turn.as_ref().and_then(TurnNodeSpec::to_node),
        transaction_timeout: Duration::from_secs(3),
    };
    for node in &answer.turn_servers {
        if node.valid() {
            if race.cloudflare.is_none() {
                race.cloudflare = Some(node.clone());
            } else if race.custom.is_none() {
                race.custom = Some(node.clone());
            }
        }
    }

    let coordinator = Arc::new(PunchCoordinator {
        udp,
        auth: punch_auth,
        controller: true,
        local_mapping: nat_profile.mapping,
        peer_mapping: answer.nat_profile.mapping,
    });

    let punching_5g = nat_profile.mapping == Mapping::Symmetric
        || answer.nat_profile.mapping == Mapping::Symmetric;
    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": if punching_5g { "punching_5g" } else { "connecting_p2p" },
            "route": "p2p",
            "detail": if punching_5g { "正在尝试打洞建立 P2P 直连" } else { "正在建立 P2P 直连" },
        }),
    );

    let started = tokio::time::Instant::now();
    let has_turn = race.custom.is_some() || race.cloudflare.is_some();
    let path = if !opts.prefer_relay && !has_turn {
        let d = tokio::time::timeout(
            Duration::from_secs(8),
            coordinator.run_with_window(&answer.candidates, LONG_PUNCH_WINDOW),
        )
        .await
        .context("P2P 打洞超时")?
        .ok_or_else(|| anyhow!("未能建立 P2P 直连且无可用 TURN 中继"))?;
        ConnectionPath::Direct(d)
    } else if opts.prefer_relay && has_turn {
        ConnectionPath::Relay(race.activate(started).await?)
    } else {
        race.connect(&coordinator, &answer.candidates).await?
    };

    let mut session = Session::new(
        sid,
        answer.negotiated_profile.mode,
        Route::Wan,
        SessionRole::Controller,
        keys,
    );
    let mut upgrade_rx = None;
    let mut upgrade_job = None;
    let transport = match path {
        ConnectionPath::Direct(direct) => {
            let detail = classify_direct_path_kind(direct.kind, direct.remote_addr);
            let route = MigratingRoute::direct(direct);
            session.set_route(route.current_route());
            ActiveTransport::Migrating {
                route,
                route_detail: detail,
            }
        }
        ConnectionPath::Relay(alloc) => {
            let proto = turn_protocol_label(alloc.measurement.protocol);
            let SocketAddr::V4(relayed) = alloc.relayed_addr else {
                anyhow::bail!("TURN 中继需要 IPv4 地址");
            };
            let _ = send_group_signal(
                &cmd_tx,
                secret,
                local_id,
                &peer_id,
                &s_label,
                &V5Signal::PunchUpdate(PunchUpdate {
                    session_id: sid,
                    candidates: Candidates {
                        relay_v4: vec![relayed],
                        ..Candidates::default()
                    },
                }),
            )
            .await;
            let peer_relay = if let Some(relay) = answer.candidates.relay_v4.first() {
                *relay
            } else {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                loop {
                    let event = signal_source.recv_until(deadline).await?
                        .context("等待对端 TURN 中继候选超时")?;
                    let HubEvent::RtcSignal { device_id, session_id, ciphertext, .. } = event else {
                        continue;
                    };
                    if device_id != peer_id || session_id != s_label {
                        continue;
                    }
                    match open_group_signal(secret, &peer_id, local_id, &s_label, &ciphertext) {
                        Ok(V5Signal::PunchUpdate(update)) if update.session_id == sid => {
                            if let Some(relay) = update.candidates.relay_v4.first() {
                                break *relay;
                            }
                        }
                        Ok(V5Signal::SessionClose(close)) => anyhow::bail!(close.reason),
                        _ => {}
                    }
                }
            };
            let route = MigratingRoute::new(alloc.attach(peer_relay.into()).await?);
            session.set_route(Route::Relay);
            let (utx, urx) = watch::channel(None);
            let coord = coordinator.clone();
            let cands = answer.candidates.clone();
            upgrade_job = Some(AbortGuard(tokio::spawn(async move {
                let _ = HotUpgradeController::new(
                    tokio::time::Instant::now(),
                    Duration::from_millis(6),
                )
                .run_coordinated(&coord, &cands, Duration::from_millis(800), utx)
                .await;
            })));
            upgrade_rx = Some(urx);
            ActiveTransport::Migrating {
                route,
                route_detail: proto,
            }
        }
    };

    Ok(EstablishedSession {
        session,
        peer_addresses: direct_peer_addresses(&answer.candidates),
        transport,
        session_id: sid,
        upgrade_rx,
        _upgrade_job: upgrade_job,
        _hub_guard,
    })
}

fn build_offline_endpoints(
    opts: &ConnectOptions,
    group_ctx: &GroupContextSnapshot,
) -> Option<ResolvedOfflineEndpoints> {
    if let Some(lan) = &opts.lan_peer {
        let mut addrs = Vec::new();
        let port = if lan.media_port == 0 {
            strata_core::v5::lan::LAN_PORT
        } else {
            lan.media_port
        };
        for ip_s in lan
            .lan_ips
            .iter()
            .chain(lan.ipv6_addrs.iter())
            .chain(lan.mesh_ips.iter())
        {
            if let Ok(ip) = ip_s.parse::<IpAddr>() {
                addrs.push(SocketAddr::new(ip, port));
            }
        }
        if !addrs.is_empty() {
            let pinned = decode_pubkey_hex(lan.ed25519_hex.as_deref().unwrap_or(""))
                .or_else(|| (!opts.ed25519_hex.is_empty()).then(|| decode_pubkey_hex(&opts.ed25519_hex)).flatten())
                .or(group_ctx.pinned_peer);
            return Some(ResolvedOfflineEndpoints {
                device_id: if lan.device_id.is_empty() {
                    opts.peer_id.clone()
                } else {
                    lan.device_id.clone()
                },
                device_code: lan.device_code.clone().unwrap_or_else(|| opts.device_code.clone()),
                pinned_peer: pinned,
                addrs,
                is_usb: lan.is_usb,
            });
        }
    }
    group_ctx.offline.clone()
}

async fn send_group_signal(
    cmd_tx: &mpsc::Sender<HubCommand>,
    secret: &GroupSecret,
    local_id: &str,
    peer_id: &str,
    session_label: &str,
    signal: &V5Signal,
) -> Result<()> {
    let ciphertext = secret.seal(
        &EnvelopeContext::Signal {
            sender: local_id,
            recipient: peer_id,
            session: session_label,
        },
        signal,
    )?;
    cmd_tx
        .send(HubCommand::RtcSignal {
            target_device_id: peer_id.to_string(),
            session_id: session_label.to_string(),
            ciphertext,
        })
        .await?;
    Ok(())
}

fn open_group_signal(
    secret: &GroupSecret,
    peer_id: &str,
    local_id: &str,
    session_label: &str,
    ciphertext: &str,
) -> Result<V5Signal> {
    secret.open(
        &EnvelopeContext::Signal {
            sender: peer_id,
            recipient: local_id,
            session: session_label,
        },
        ciphertext,
    )
}

pub async fn run_network_diagnostics(turn_cfg_json: Option<&str>, sink: CallbackSink) {
    let turn_race = turn_cfg_json
        .and_then(|s| serde_json::from_str::<TurnConfigSpec>(s).ok())
        .map(|cfg| TurnTransportRace {
            custom: cfg.custom.and_then(|n| n.to_node()),
            cloudflare: cfg.cloudflare.and_then(|n| n.to_node()),
            transaction_timeout: Duration::from_secs(3),
        });
    match diagnose_network(Duration::from_secs(4), turn_race.as_ref()).await {
        Ok(report) => {
            sink.emit_json(EVENT_DIAG, &build_diag_json(&report));
        }
        Err(e) => {
            sink.emit_json(
                EVENT_DIAG,
                &json!({
                    "error": e.to_string(),
                    "summary_zh": "网络诊断执行失败，请检查网络权限",
                    "recommendations_zh": ["请确认本地网络权限已开启"],
                }),
            );
        }
    }
}

fn split_host_port(raw: &str) -> (&str, Option<u16>) {
    if let Some(rest) = raw.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
            return (host, port);
        }
    }
    if let Some((h, p)) = raw.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h, Some(port));
        }
    }
    (raw, None)
}

fn non_empty(a: &str, b: &str) -> String {
    if !a.trim().is_empty() {
        a.trim().to_string()
    } else {
        b.trim().to_string()
    }
}

pub(crate) fn select_assist_signaling(opts: &ConnectOptions) -> AssistSignaling {
    let assist_worker = sanitize_worker_url(&opts.assist_worker_url);
    let fallback_worker = sanitize_worker_url(&opts.worker_url);
    let worker_url = if !assist_worker.is_empty() {
        assist_worker
    } else {
        fallback_worker
    };
    if !worker_url.is_empty() {
        AssistSignaling::Worker(worker_url)
    } else if !opts.assist_mqtt_url.trim().is_empty() {
        AssistSignaling::Emqx(opts.assist_mqtt_url.trim().to_string())
    } else if !opts.mqtt_url.trim().is_empty() {
        AssistSignaling::Emqx(opts.mqtt_url.trim().to_string())
    } else {
        AssistSignaling::Emqx(DEFAULT_EMQX_URL.to_string())
    }
}
