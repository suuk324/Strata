use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use lumadesk_capture::capture_desktop_thumbnail_jpeg;
use lumadesk_input::{lock_workstation, set_clipboard_image_png, switch_foreground_ime_english, MAX_CLIPBOARD_IMAGE_BYTES};
use lumadesk_net::apps::{enumerate_quick_launch_apps, launch_quick_app_by_id};
use lumadesk_net::discovery::collect_host_ip_inventory;
use lumadesk_net::file_transfer::{file_failure, list_directory, ActiveDownload, FileTransferManager};
use lumadesk_net::privacy::disable_privacy_curtain;
use lumadesk_net::server::{
    sha256_bytes, spawn_clipboard_watcher, HostServer, MicUplinkController, MicUplinkReport,
    OutboundClipboard, WebRtcDatagram,
};
use lumadesk_net::terminal::{TerminalCommand, TerminalEvent, TerminalWorker};
use lumadesk_proto::control::{
    decode_control_payload, ControlMsgType, FileChunkMsg, FileCompleteMsg, FileDownloadReq,
    FileUploadInit, TerminalOpenMsg, TerminalStatusKind, TerminalStatusMsg, ThumbnailResponse,
};
use lumadesk_proto::crypto::random_bytes;
use lumadesk_proto::media::InputEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strata_core::group::GroupSecret;
use strata_core::rtc::{
    BweKind, Candidate, CandidateKind, ChannelId, Codec, Event, MediaKind, MediaTime, Mid, Output,
    Peer, CONTROL, INPUT,
};
use strata_core::transport::{receive_relay, UdpSockets};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::device_group::Signal;
use crate::group_capture::{CaptureCommand, CaptureFrame, CaptureWorker};

const IMAGE_CLIPBOARD_CHUNK_BYTES: usize = 96 * 1024;
const IMAGE_CLIPBOARD_MAX_CHUNKS: usize = 64;

#[derive(Default)]
struct ImageClipboardAssembler {
    id: String,
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    total_bytes: usize,
}

impl ImageClipboardAssembler {
    fn push(&mut self, id: String, index: usize, total: usize, data_b64: &str) -> Option<Vec<u8>> {
        if id.is_empty() || total == 0 || total > IMAGE_CLIPBOARD_MAX_CHUNKS || index >= total {
            return None;
        }
        let raw = STANDARD.decode(data_b64).ok()?;
        if raw.len() > IMAGE_CLIPBOARD_CHUNK_BYTES {
            return None;
        }
        if self.id != id || self.total != total {
            self.id = id;
            self.total = total;
            self.parts = vec![None; total];
            self.received = 0;
            self.total_bytes = 0;
        }
        if self.parts[index].is_some() {
            return None;
        }
        let next_bytes = self.total_bytes.checked_add(raw.len())?;
        if next_bytes > MAX_CLIPBOARD_IMAGE_BYTES {
            self.reset();
            return None;
        }
        self.total_bytes = next_bytes;
        self.parts[index] = Some(raw);
        self.received += 1;
        if self.received != self.total {
            return None;
        }
        let mut combined = Vec::with_capacity(self.total_bytes);
        for part in self.parts.drain(..) {
            combined.extend_from_slice(&part?);
        }
        self.reset();
        Some(combined)
    }

    fn reset(&mut self) {
        self.id.clear();
        self.total = 0;
        self.parts.clear();
        self.received = 0;
        self.total_bytes = 0;
    }
}

pub struct HostSession {
    pub remote: String,
    pub id: String,
    peer: Peer,
    started: Instant,
    challenge: [u8; 32],
    authenticated: bool,
    connected: bool,
    disconnected_since: Option<Instant>,
    disconnect_requested_at: Option<Instant>,
    cleaned: bool,
    control: Option<ChannelId>,
    input: Option<ChannelId>,
    media: HashMap<MediaKind, Mid>,
    capture: Option<CaptureWorker>,
    base_v4: Option<SocketAddr>,
    base_v6: Option<SocketAddr>,
    candidates: Vec<Candidate>,
    pending_punch_srflx: Vec<SocketAddr>,
    sockets: Option<UdpSockets>,
    next_gather: Instant,
    bitrate_limit: u32,
    estimate_kbps: Option<u32>,
    remote_candidates_count: usize,
    selected_route: Option<(CandidateKind, CandidateKind)>,
    outbound_control: VecDeque<Value>,
    clip_stop: Arc<AtomicBool>,
    clip_rx: Option<mpsc::Receiver<OutboundClipboard>>,
    last_remote_clip: Arc<Mutex<String>>,
    last_remote_img_hash: Arc<Mutex<[u8; 32]>>,
    image_clip_assembler: ImageClipboardAssembler,
    file_manager: FileTransferManager,
    file_download: Option<ActiveDownload>,
    terminals: HashMap<u32, TerminalWorker>,
    terminal_events_tx: mpsc::Sender<(u32, TerminalEvent)>,
    terminal_events_rx: mpsc::Receiver<(u32, TerminalEvent)>,
    mic_uplink: MicUplinkController,
    async_control_tx: mpsc::Sender<Value>,
    async_control_rx: mpsc::Receiver<Value>,
    thumbnail_inflight: Arc<AtomicBool>,
    last_host_state_json: Option<Vec<u8>>,
    last_host_state_poll: Instant,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Auth {
        proof: String,
        codec: Option<String>,
    },
    Disconnect,
    Keyframe,
    Display {
        index: u32,
    },
    Window {
        hwnd: String,
    },
    Sources,
    Input {
        events: Vec<InputEvent>,
    },
    ReleaseInput,
    InputKeepalive,
    SetClipboard {
        text: String,
    },
    GetClipboard,
    ImageClipboard {
        id: String,
        index: usize,
        total: usize,
        data_b64: String,
    },
    Quality {
        bitrate_kbps: u32,
        full_range: Option<bool>,
        hdr10: Option<bool>,
        yuv444: Option<bool>,
        width: Option<u32>,
        height: Option<u32>,
        fps: Option<u32>,
        codec: Option<String>,
    },
    Privacy {
        mode: String,
    },
    Lock,
    PowerAction {
        action: String,
    },
    SendCtrlAltDel,
    HostMute {
        mute: bool,
    },
    GameImeEnglish,
    AppListReq,
    LaunchAppReq {
        id: String,
        #[allow(dead_code)]
        path: Option<String>,
    },
    ThumbnailReq,
    FileListReq {
        path: String,
    },
    FileDownloadReq {
        transfer_id: String,
        remote_path: String,
        offset: u64,
    },
    FileUploadInit {
        transfer_id: String,
        file_name: String,
        target_dir: Option<String>,
        total_size: u64,
        offset: u64,
    },
    FileChunk {
        transfer_id: String,
        offset: u64,
        data_b64: String,
    },
    FileComplete {
        transfer_id: String,
        total_size: u64,
        sha256_hex: String,
        ok: bool,
        error: Option<String>,
    },
    TerminalOpen {
        term_id: u32,
        cols: u16,
        rows: u16,
        shell: Option<String>,
    },
    TerminalData {
        term_id: u32,
        data_b64: String,
    },
    TerminalResize {
        term_id: u32,
        cols: u16,
        rows: u16,
    },
    TerminalClose {
        term_id: u32,
    },
    MicAudio {
        generation: u32,
        packet_b64: String,
    },
    MicStop {
        generation: u32,
    },
}

impl HostSession {
    pub fn new(
        server: &HostServer,
        remote: String,
        id: String,
        offer: &str,
    ) -> Result<(Self, Signal)> {
        let settings = server.store.settings();
        ensure!(
            settings.allow_remote_control && !settings.require_manual_approval,
            "宿主策略要求手动确认或已关闭远控"
        );
        ensure!(!server.store.telemetry().connected, "宿主已有远程会话");
        let now = Instant::now();
        let (terminal_events_tx, terminal_events_rx) = mpsc::channel(128);
        let (async_control_tx, async_control_rx) = mpsc::channel(64);
        let mut host = Self {
            remote,
            id,
            peer: Peer::new(now, true),
            started: now,
            challenge: random_bytes(),
            authenticated: false,
            connected: false,
            disconnected_since: None,
            disconnect_requested_at: None,
            cleaned: false,
            control: None,
            input: None,
            media: HashMap::new(),
            capture: None,
            base_v4: None,
            base_v6: None,
            candidates: Vec::new(),
            pending_punch_srflx: Vec::new(),
            sockets: None,
            next_gather: now,
            bitrate_limit: settings.default_bitrate_kbps,
            estimate_kbps: None,
            remote_candidates_count: 0,
            selected_route: None,
            outbound_control: VecDeque::new(),
            clip_stop: Arc::new(AtomicBool::new(false)),
            clip_rx: None,
            last_remote_clip: Arc::new(Mutex::new(String::new())),
            last_remote_img_hash: Arc::new(Mutex::new([0u8; 32])),
            image_clip_assembler: ImageClipboardAssembler::default(),
            file_manager: FileTransferManager::new(),
            file_download: None,
            terminals: HashMap::new(),
            terminal_events_tx,
            terminal_events_rx,
            mic_uplink: MicUplinkController::default(),
            async_control_tx,
            async_control_rx,
            thumbnail_inflight: Arc::new(AtomicBool::new(false)),
            last_host_state_json: None,
            last_host_state_poll: now,
        };
        host.gather(server, now);
        let answer = host.peer.answer(offer)?;
        tracing::info!(
            "WebRTC session initialized (session={}, remote={}, local_candidates={})",
            host.id,
            host.remote,
            host.candidates.len()
        );
        Ok((host, Signal::Answer { sdp: answer }))
    }

    pub fn matches(&self, peer: &str, session: &str) -> bool {
        self.remote == peer && self.id == session
    }

    pub fn is_authenticated(&self) -> bool {
        self.authenticated
    }

    #[cfg(test)]
    pub fn mark_authenticated_for_test(&mut self) {
        self.authenticated = true;
    }

    pub fn diagnostics_summary(&self) -> String {
        let route = match self.selected_route {
            Some((local, remote)) => format!("{local:?}->{remote:?}"),
            None => "none".into(),
        };
        format!(
            "session={}, remote={}, dtls={}, auth={}, remote_candidates={}, route={}",
            self.id,
            self.remote,
            self.connected,
            self.authenticated,
            self.remote_candidates_count,
            route
        )
    }

    pub fn signal(&mut self, message: Signal) -> Result<Option<Signal>> {
        match message {
            Signal::Candidate {
                candidate,
                username_fragment,
                ..
            } => {
                if let Ok(mut candidate) = Candidate::from_sdp_string(&candidate) {
                    if let Some(ufrag) = username_fragment {
                        candidate.set_ufrag(&ufrag);
                    }
                    self.remote_candidates_count += 1;
                    tracing::info!(
                        "WebRTC remote candidate #{} injected (session={}, kind={:?}, addr={})",
                        self.remote_candidates_count,
                        self.id,
                        candidate.kind(),
                        candidate.addr()
                    );
                    if candidate.kind() == CandidateKind::ServerReflexive
                        && candidate.addr().is_ipv4()
                        && !self.connected
                    {
                        self.pending_punch_srflx.push(candidate.addr());
                    }
                    self.peer.add_remote(candidate);
                }
            }
            Signal::Restart { sdp } if self.authenticated => {
                let sdp = self.peer.answer(&sdp)?;
                self.started = Instant::now();
                self.connected = false;
                self.next_gather = Instant::now();
                self.candidates.clear();
                self.selected_route = None;
                tracing::info!("WebRTC ICE restart accepted (session={}, remote={})", self.id, self.remote);
                return Ok(Some(Signal::Answer { sdp }));
            }
            _ => {}
        }
        Ok(None)
    }

    pub fn receive(&mut self, packet: WebRtcDatagram) {
        let now = Instant::now();
        if let Some(relay) = packet.relay {
            let _ = receive_relay(&mut self.peer, now, packet.source, relay, &packet.data);
        } else {
            let base = if packet.source.is_ipv4() {
                self.base_v4
            } else {
                self.base_v6
            };
            if let Some(destination) = base {
                let _ = self
                    .peer
                    .receive(now, packet.source, destination, &packet.data);
            }
        }
    }

    fn gather(&mut self, server: &HostServer, now: Instant) -> Vec<Signal> {
        if now < self.next_gather {
            return Vec::new();
        }
        self.next_gather = if self.connected {
            now + Duration::from_secs(2)
        } else {
            now + Duration::from_millis(400)
        };
        if self.sockets.is_none() {
            if let Some(socket) = server.shared_udp_socket() {
                self.sockets = UdpSockets::new(Some(socket.v4.clone()), socket.v6.clone()).ok();
            }
        }
        let Some(sockets) = &self.sockets else {
            return Vec::new();
        };
        let inv = collect_host_ip_inventory();
        let v4 = inv
            .lan_ipv4s
            .iter()
            .find_map(|ip| ip.parse().ok())
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST);
        let v6 = inv.stable_ipv6s.iter().find_map(|ip| ip.parse().ok());
        self.base_v4 = sockets.endpoint(IpAddr::V4(v4)).ok();
        self.base_v6 = v6.and_then(|ip| sockets.endpoint(IpAddr::V6(ip)).ok());
        let mut found = Vec::new();
        for base in [self.base_v4, self.base_v6].into_iter().flatten() {
            found.extend(sockets.host(base.ip()));
            if let Some(mapped) = server
                .live_stun_public_addr()
                .and_then(|addr| addr.parse().ok())
            {
                if mapped != base {
                    found.extend(sockets.reflexive(base.ip(), mapped));
                }
            }
        }
        // Direct-first 1.5s head start: only advertise TURN relay if direct Host/Srflx
        // P2P has not connected within 1.5s, preventing premature Relay nomination on 5G.
        if !self.connected && self.started.elapsed() >= Duration::from_millis(1500) {
            if let Some(relay) = server
                .live_turn_relay_addr()
                .and_then(|addr| addr.parse::<SocketAddr>().ok())
            {
                if let Some(base) = if relay.is_ipv4() { self.base_v4 } else { self.base_v6 } {
                    found.extend(sockets.relayed(base.ip(), relay));
                }
            }
        }
        let mut signals = Vec::new();
        for candidate in found {
            if self
                .candidates
                .iter()
                .any(|known| known.addr() == candidate.addr() && known.kind() == candidate.kind())
            {
                continue;
            }
            self.peer.add_local(candidate.clone());
            signals.push(Signal::Candidate {
                candidate: candidate.to_sdp_string(),
                sdp_mid: None,
                username_fragment: None,
            });
            self.candidates.push(candidate);
        }
        signals
    }

    pub async fn recv_capture_frame(&mut self) -> Option<CaptureFrame> {
        match &mut self.capture {
            Some(capture) => capture.frames.recv().await,
            None => std::future::pending().await,
        }
    }

    pub async fn poll_outputs(
        &mut self,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<Instant> {
        if !self.pending_punch_srflx.is_empty() {
            let targets = std::mem::take(&mut self.pending_punch_srflx);
            if let Some(sock) = server.shared_udp_socket() {
                tracing::info!(
                    "Firing NAT3/5G neighborhood pinhole spray for WebRTC srflx={:?}",
                    targets
                );
                tokio::spawn(async move {
                    let mut ports: Vec<SocketAddr> = Vec::with_capacity(targets.len() * 65);
                    for addr in targets {
                        if addr.port() > 1024 {
                            for delta in -32i32..=32i32 {
                                let p = (addr.port() as i32 + delta).clamp(1025, 65534) as u16;
                                ports.push(SocketAddr::new(addr.ip(), p));
                            }
                        }
                    }
                    // Minimal 8-byte non-STUN pinhole packet (ignored by str0m, opens NAT3 pinholes for 5G NAT4).
                    let pinhole = b"STRATA\x00\x01";
                    for delay_ms in [0u64, 120, 280, 500] {
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                        for &dst in &ports {
                            let _ = sock.send_to(pinhole, dst).await;
                        }
                    }
                });
            }
        }
        self.flush_outbound_control()?;
        let mut next = Instant::now() + Duration::from_millis(5);
        for _ in 0..2048 {
            match self.peer.poll()? {
                Output::Timeout(at) => {
                    next = at;
                    break;
                }
                Output::Transmit(tx) => {
                    let _ = server
                        .send_webrtc_datagram(tx.source, tx.destination, &tx.contents)
                        .await;
                }
                Output::Event(event) => self.event(event, server, secret, local)?,
            }
        }
        Ok(next)
    }

    pub async fn ingest_capture_frame(
        &mut self,
        first: CaptureFrame,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<Instant> {
        let now = Instant::now();
        let audio_enabled = server.store.settings().audio_enabled;
        let mut capture_controls = Vec::new();
        let process = |frame: CaptureFrame,
                           media: &HashMap<MediaKind, Mid>,
                           peer: &mut Peer,
                           controls: &mut Vec<Value>|
         -> Result<()> {
            match frame {
                CaptureFrame::Video(codec, ts, bytes) => {
                    if let Some(&mid) = media.get(&MediaKind::Video) {
                        let _ = peer.write_media(
                            mid,
                            codec,
                            now,
                            MediaTime::from_micros(ts),
                            bytes,
                        );
                    }
                }
                CaptureFrame::Audio(ts, bytes) => {
                    if audio_enabled {
                        if let Some(&mid) = media.get(&MediaKind::Audio) {
                            let _ = peer.write_media(
                                mid,
                                Codec::Opus,
                                now,
                                MediaTime::from_micros(ts),
                                bytes,
                            );
                        }
                    }
                }
                CaptureFrame::Control(value) => controls.push(value),
                CaptureFrame::Failed(error) => anyhow::bail!("{error}"),
            }
            Ok(())
        };
        process(first, &self.media, &mut self.peer, &mut capture_controls)?;
        if let Some(capture) = &mut self.capture {
            while let Ok(frame) = capture.frames.try_recv() {
                process(frame, &self.media, &mut self.peer, &mut capture_controls)?;
            }
        }
        for value in capture_controls {
            self.send_control(value)?;
        }
        self.poll_outputs(server, secret, local).await
    }

    pub async fn tick(
        &mut self,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<(Vec<Signal>, Instant)> {
        let now = Instant::now();
        let settings = server.store.settings();
        ensure!(
            settings.allow_remote_control
                && !settings.require_manual_approval
                && !server.store.telemetry().connected,
            "宿主远控策略已变化"
        );
        ensure!(
            self.authenticated || self.started.elapsed() < Duration::from_secs(20),
            "WebRTC 设备组认证超时"
        );
        ensure!(
            self.disconnected_since
                .is_none_or(|since| now.duration_since(since) < Duration::from_secs(30)),
            "WebRTC ICE 恢复超时"
        );
        let candidates = self.gather(server, now);
        self.flush_outbound_control()?;
        self.peer.timeout(now)?;
        if let Some(requested_at) = self.disconnect_requested_at {
            if (self.outbound_control.is_empty() && requested_at.elapsed() >= Duration::from_millis(600))
                || requested_at.elapsed() >= Duration::from_millis(1500)
            {
                anyhow::bail!("客户端主动断开 WebRTC 会话");
            }
            let next = self.poll_outputs(server, secret, local).await?;
            return Ok((candidates, next));
        }
        self.poll_background_streams(server, now)?;
        let mut capture_controls = Vec::new();
        if let Some(capture) = &mut self.capture {
            ensure!(
                !capture.frames.is_closed() || !capture.frames.is_empty(),
                "WebRTC 捕获已停止"
            );
            while let Ok(frame) = capture.frames.try_recv() {
                match frame {
                    CaptureFrame::Video(codec, ts, bytes) => {
                        if let Some(&mid) = self.media.get(&MediaKind::Video) {
                            let _ = self.peer.write_media(
                                mid,
                                codec,
                                now,
                                MediaTime::from_micros(ts),
                                bytes,
                            );
                        }
                    }
                    CaptureFrame::Audio(ts, bytes) => {
                        if settings.audio_enabled {
                            if let Some(&mid) = self.media.get(&MediaKind::Audio) {
                                let _ = self.peer.write_media(
                                    mid,
                                    Codec::Opus,
                                    now,
                                    MediaTime::from_micros(ts),
                                    bytes,
                                );
                            }
                        }
                    }
                    CaptureFrame::Control(value) => capture_controls.push(value),
                    CaptureFrame::Failed(error) => anyhow::bail!("{error}"),
                }
            }
        }
        for value in capture_controls {
            self.send_control(value)?;
        }
        let next = self.poll_outputs(server, secret, local).await?;
        Ok((candidates, next))
    }

    fn event(
        &mut self,
        event: Event,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<()> {
        if self.authenticated {
            if let Some(route) = self.peer.route(&event) {
                let describe = |kind| match kind {
                    CandidateKind::Host => "host",
                    CandidateKind::ServerReflexive => "srflx",
                    CandidateKind::PeerReflexive => "prflx",
                    CandidateKind::Relayed => "relay",
                };
                if self.selected_route != Some((route.local, route.remote)) {
                    self.selected_route = Some((route.local, route.remote));
                    tracing::info!(
                        "WebRTC ICE selected pair: local={}, remote={}, rtt_ms={:?} (session={})",
                        describe(route.local),
                        describe(route.remote),
                        route.rtt.map(|rtt| rtt.as_millis() as u64),
                        self.id
                    );
                }
                let _ = self.send_control(json!({"type":"route","local":describe(route.local),
                    "remote":describe(route.remote),"rtt_ms":route.rtt.map(|rtt| rtt.as_millis() as u64)}));
            }
        }
        match event {
            Event::Connected => {
                self.connected = true;
                tracing::info!(
                    "WebRTC DTLS connected (session={}, remote={}, remote_candidates={})",
                    self.id,
                    self.remote,
                    self.remote_candidates_count
                );
            }
            Event::IceConnectionStateChange(state) if state.is_disconnected() => {
                self.disconnected_since = Some(Instant::now());
                tracing::warn!("WebRTC ICE disconnected, waiting for recovery (session={})", self.id);
                if let Some(capture) = &self.capture {
                    capture.command(CaptureCommand::Release);
                }
            }
            Event::IceConnectionStateChange(state) if state.is_connected() => {
                self.disconnected_since = None;
                tracing::info!("WebRTC ICE connected/recovered (session={})", self.id);
            }
            Event::MediaAdded(media) => {
                self.media.insert(media.kind, media.mid);
            }
            Event::ChannelOpen(id, label) if label == INPUT => self.input = Some(id),
            Event::ChannelOpen(id, label) if label == CONTROL => {
                ensure!(self.control.is_none(), "重复的控制通道");
                self.control = Some(id);
                self.send_control(
                    json!({"type":"challenge","challenge":URL_SAFE_NO_PAD.encode(self.challenge)}),
                )?;
            }
            Event::ChannelClose(id) if Some(id) == self.control => {
                anyhow::bail!("WebRTC 控制通道已关闭")
            }
            Event::ChannelData(data) if Some(data.id) == self.input && self.authenticated => {
                if data.data.len() <= 4096 {
                    if let Ok(events) = serde_json::from_slice::<Vec<InputEvent>>(&data.data) {
                        self.input(events);
                    }
                }
            }
            Event::ChannelData(data) if Some(data.id) == self.control => {
                if data.data.len() <= 262_144 {
                    if let Ok(message) = serde_json::from_slice::<Control>(&data.data) {
                        self.control(message, server, secret, local)?;
                    }
                }
            }
            Event::KeyframeRequest(_) => self.capture_command(CaptureCommand::Keyframe),
            Event::EgressBitrateEstimate(
                BweKind::Twcc { estimate, .. } | BweKind::Remb { estimate, .. },
            ) => {
                self.estimate_kbps = Some((estimate.as_f64() / 1000.0) as u32);
                self.update_bitrate();
            }
            _ => {}
        }
        Ok(())
    }

    fn control(
        &mut self,
        command: Control,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<()> {
        if !self.authenticated {
            let Control::Auth { proof, codec } = command else {
                return Ok(());
            };
            let proof = URL_SAFE_NO_PAD.decode(proof)?;
            ensure!(
                self.connected
                    && secret.verify_proof(&self.remote, local, &self.id, &self.challenge, &proof),
                "设备组认证失败"
            );
            let &mid = self.media.get(&MediaKind::Video).context("未协商视频轨")?;
            let prefers_hevc = codec.as_deref() == Some("hevc");
            let codec = if prefers_hevc && self.peer.supports_codec(mid, Codec::H265) {
                Codec::H265
            } else if self.peer.supports_codec(mid, Codec::H264) {
                Codec::H264
            } else {
                Codec::H265
            };
            ensure!(self.peer.supports_codec(mid, codec), "未协商 H.264 或 HEVC");
            self.send_control(json!({"type":"authenticated","proof":URL_SAFE_NO_PAD.encode(secret.proof(local, &self.remote, &self.id, &self.challenge))}))?;
            self.capture = Some(CaptureWorker::start(server.clone(), codec)?);
            self.authenticated = true;
            let (clip_tx, clip_rx) = mpsc::channel(16);
            self.clip_rx = Some(clip_rx);
            spawn_clipboard_watcher(
                self.clip_stop.clone(),
                server.store.clone(),
                self.last_remote_clip.clone(),
                self.last_remote_img_hash.clone(),
                move |item| {
                    let _ = clip_tx.try_send(item);
                },
            );
            self.send_typed_control("capabilities", &server.current_capabilities())?;
            self.maybe_send_host_state(server, true)?;
            tracing::info!(
                "WebRTC group authentication succeeded (session={}, remote={}, codec={:?}, remote_candidates={})",
                self.id,
                self.remote,
                codec,
                self.remote_candidates_count
            );
            return Ok(());
        }
        match command {
            Control::Auth { .. } => {}
            Control::Disconnect => {
                if self.disconnect_requested_at.is_none() {
                    let audio_restored = self.cleanup_resources(server);
                    self.disconnect_requested_at = Some(Instant::now());
                    let _ = self.send_control(json!({
                        "type": "disconnected_ack",
                        "audio_restored": audio_restored,
                    }));
                }
            }
            Control::Keyframe => self.capture_command(CaptureCommand::Keyframe),
            Control::Display { index } => self.capture_command(CaptureCommand::Display(index)),
            Control::Window { hwnd } => {
                if let Ok(hwnd) = hwnd.parse() {
                    self.capture_command(CaptureCommand::Window(hwnd));
                }
            }
            Control::Sources => self.capture_command(CaptureCommand::Sources),
            Control::Input { events } => self.input(events),
            Control::InputKeepalive => self.capture_command(CaptureCommand::InputKeepalive),
            Control::ReleaseInput => self.capture_command(CaptureCommand::Release),
            Control::SetClipboard { text } if text.len() <= 131_072 => {
                *self.last_remote_clip.lock().unwrap() = text.clone();
                self.capture_command(CaptureCommand::SetClipboard(text));
            }
            Control::GetClipboard => self.capture_command(CaptureCommand::GetClipboard),
            Control::ImageClipboard {
                id,
                index,
                total,
                data_b64,
            } if server.store.state().settings.allow_clipboard => {
                if let Some(png) = self.image_clip_assembler.push(id, index, total, &data_b64) {
                    *self.last_remote_img_hash.lock().unwrap() = sha256_bytes(&png);
                    let _ = set_clipboard_image_png(&png);
                }
            }
            Control::Quality {
                bitrate_kbps,
                full_range,
                hdr10,
                yuv444,
                width,
                height,
                fps,
                codec,
            } => {
                self.bitrate_limit = bitrate_kbps.clamp(500, 50_000);
                self.update_bitrate();
                if let (Some(full_range), Some(hdr10), Some(yuv444)) = (full_range, hdr10, yuv444) {
                    let codec = match codec.as_deref() {
                        Some("hevc") => Some(Codec::H265),
                        Some("h264") => Some(Codec::H264),
                        _ => None,
                    }
                    .filter(|&codec| {
                        self.media
                            .get(&MediaKind::Video)
                            .is_some_and(|&mid| self.peer.supports_codec(mid, codec))
                    });
                    self.capture_command(CaptureCommand::Format {
                        full_range,
                        hdr10,
                        yuv444,
                        width: width.unwrap_or_default(),
                        height: height.unwrap_or_default(),
                        fps,
                        codec,
                    });
                }
            }
            Control::Privacy { mode } if matches!(mode.as_str(), "off" | "black" | "wallpaper") => {
                if !server.store.settings().allow_input_control {
                    self.send_notice("ERR_CONTROL_DISABLED", "电脑端已禁止远程控制操作（当前为仅观看模式）")?;
                } else {
                    self.capture_command(CaptureCommand::Privacy(mode));
                }
            }
            Control::Lock => self.capture_command(CaptureCommand::Lock),
            Control::PowerAction { action } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice("ERR_CONTROL_DISABLED", "电脑端已禁止远程控制操作（当前为仅观看模式）")?;
                } else {
                    server
                        .store
                        .record_audit("power_action", &self.remote, &action);
                    match action.as_str() {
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
            Control::HostMute { mute } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice("ERR_CONTROL_DISABLED", "电脑端已禁止远程控制操作（当前为仅观看模式）")?;
                } else {
                    self.capture_command(CaptureCommand::HostMute(mute));
                }
            }
            Control::GameImeEnglish => {
                if server.store.state().settings.auto_en_ime_in_game {
                    switch_foreground_ime_english();
                }
            }
            Control::SendCtrlAltDel if server.store.settings().allow_input_control => {
                if !lumadesk_net::server::send_sas_via_service_pipe() {
                    self.send_notice("ERR_NO_SVC", "发送 Ctrl+Alt+Del 需要安装 Strata 系统服务")?;
                }
            }
            Control::AppListReq => {
                let tx = self.async_control_tx.clone();
                tokio::spawn(async move {
                    if let Ok(apps) = tokio::task::spawn_blocking(enumerate_quick_launch_apps).await {
                        let _ = tx
                            .send(json!({"type": "app_list_resp", "apps": apps}))
                            .await;
                    }
                });
            }
            Control::LaunchAppReq { id, .. } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice("ERR_CONTROL_DISABLED", "电脑端已禁止远程控制操作（当前为仅观看模式）")?;
                } else {
                    let tx = self.async_control_tx.clone();
                    tokio::spawn(async move {
                        let app_id = id.clone();
                        match tokio::task::spawn_blocking(move || launch_quick_app_by_id(&app_id)).await {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => {
                                let _ = tx
                                    .send(json!({"type": "notice", "code": "ERR_LAUNCH_APP", "message": format!("无法启动应用：{error}")}))
                                    .await;
                            }
                            Err(_) => {}
                        }
                    });
                }
            }
            Control::ThumbnailReq => {
                if !self.thumbnail_inflight.swap(true, Ordering::AcqRel) {
                    let tx = self.async_control_tx.clone();
                    let inflight = self.thumbnail_inflight.clone();
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(|| capture_desktop_thumbnail_jpeg(480, 270, 72)).await;
                        inflight.store(false, Ordering::Release);
                        if let Ok(Ok((jpeg, w, h))) = res {
                            let resp = ThumbnailResponse {
                                jpeg_b64: STANDARD.encode(jpeg),
                                width: w,
                                height: h,
                            };
                            if let Ok(mut value) = serde_json::to_value(resp) {
                                if let Some(obj) = value.as_object_mut() {
                                    obj.insert("type".into(), json!("thumbnail_resp"));
                                    let _ = tx.send(value).await;
                                }
                            }
                        }
                    });
                }
            }
            Control::FileListReq { path } => {
                let allow = server.store.state().settings.allow_file_transfer;
                let tx = self.async_control_tx.clone();
                tokio::spawn(async move {
                    let resp = if allow {
                        let req_path = path.clone();
                        tokio::task::spawn_blocking(move || list_directory(&req_path))
                            .await
                            .unwrap_or_else(|_| lumadesk_proto::control::FileListResp {
                                path,
                                entries: Vec::new(),
                                error: Some("读取目录失败".into()),
                            })
                    } else {
                        lumadesk_proto::control::FileListResp {
                            path,
                            entries: Vec::new(),
                            error: Some("电脑端未开启文件传输".into()),
                        }
                    };
                    if let Ok(mut value) = serde_json::to_value(resp) {
                        if let Some(obj) = value.as_object_mut() {
                            obj.insert("type".into(), json!("file_list_resp"));
                            let _ = tx.send(value).await;
                        }
                    }
                });
            }
            Control::FileDownloadReq {
                transfer_id,
                remote_path,
                offset,
            } => {
                if !server.store.state().settings.allow_file_transfer {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "电脑端未开启文件传输".into()),
                    )?;
                } else if self.file_download.is_some() {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "已有下载任务进行中".into()),
                    )?;
                } else {
                    self.file_download = Some(ActiveDownload::start(FileDownloadReq {
                        transfer_id,
                        remote_path,
                        offset,
                    }));
                }
            }
            Control::FileUploadInit {
                transfer_id,
                file_name,
                target_dir,
                total_size,
                offset,
            } => {
                let settings = server.store.state().settings;
                if !settings.allow_file_transfer {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "电脑端未开启文件传输".into()),
                    )?;
                } else {
                    let init = FileUploadInit {
                        transfer_id: transfer_id.clone(),
                        file_name,
                        target_dir,
                        total_size,
                        offset,
                    };
                    match self.file_manager.init_upload(&init, &settings.file_save_dir) {
                        Ok(()) => self.send_control(json!({
                            "type": "file_chunk_ack",
                            "transfer_id": transfer_id,
                            "offset": offset,
                        }))?,
                        Err(error) => self.send_typed_control(
                            "file_complete",
                            &file_failure(transfer_id, format!("无法开始上传: {error}")),
                        )?,
                    }
                }
            }
            Control::FileChunk {
                transfer_id,
                offset,
                data_b64,
            } => {
                if self.file_manager.has_upload(&transfer_id) {
                    let result = if server.store.state().settings.allow_file_transfer {
                        self.file_manager.write_upload_chunk(&FileChunkMsg {
                            transfer_id: transfer_id.clone(),
                            offset,
                            data_b64,
                        })
                    } else {
                        Err(anyhow::anyhow!("电脑端已关闭文件传输"))
                    };
                    match result {
                        Ok(()) => self.send_control(json!({
                            "type": "file_chunk_ack",
                            "transfer_id": transfer_id,
                            "offset": offset,
                        }))?,
                        Err(error) => {
                            self.file_manager.cancel_upload(&transfer_id);
                            self.send_typed_control(
                                "file_complete",
                                &file_failure(transfer_id, format!("上传中断: {error}")),
                            )?;
                        }
                    }
                }
            }
            Control::FileComplete {
                transfer_id,
                total_size,
                sha256_hex,
                ok,
                error,
            } => {
                if !ok
                    && self
                        .file_download
                        .as_ref()
                        .is_some_and(|job| job.transfer_id == transfer_id)
                {
                    self.file_download = None;
                }
                if self.file_manager.has_upload(&transfer_id) {
                    let done = FileCompleteMsg {
                        transfer_id: transfer_id.clone(),
                        total_size,
                        sha256_hex,
                        ok,
                        error,
                    };
                    let res = if server.store.state().settings.allow_file_transfer {
                        self.file_manager.finalize_upload(&done)
                    } else {
                        self.file_manager.cancel_upload(&transfer_id);
                        file_failure(transfer_id, "电脑端已关闭文件传输".into())
                    };
                    self.send_typed_control("file_complete", &res)?;
                }
            }
            Control::TerminalOpen {
                term_id,
                cols,
                rows,
                shell,
            } => {
                self.open_terminal(
                    server,
                    TerminalOpenMsg {
                        term_id,
                        cols,
                        rows,
                        shell,
                    },
                )?;
            }
            Control::TerminalData { term_id, data_b64 } => {
                if let Ok(bytes) = STANDARD.decode(data_b64) {
                    if bytes.len() <= 64 * 1024 {
                        self.submit_terminal(server, term_id, TerminalCommand::Write(bytes))?;
                    }
                }
            }
            Control::TerminalResize { term_id, cols, rows } => {
                self.submit_terminal(server, term_id, TerminalCommand::Resize(cols, rows))?;
            }
            Control::TerminalClose { term_id } => {
                if self.terminals.remove(&term_id).is_some() {
                    self.send_terminal_status(term_id, TerminalStatusKind::Closed, None)?;
                }
            }
            Control::MicAudio {
                generation,
                packet_b64,
            } => {
                if packet_b64.len() <= 2048 {
                    if let Ok(bytes) = STANDARD.decode(packet_b64) {
                        let settings = server.store.settings();
                        if let Some(report) =
                            self.mic_uplink.process_packet(&settings, generation, &bytes)
                        {
                            self.send_mic_report(report)?;
                        }
                    }
                }
            }
            Control::MicStop { generation } => {
                self.mic_uplink.stop_generation(generation);
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_background_streams(&mut self, server: &Arc<HostServer>, now: Instant) -> Result<()> {
        if !self.authenticated || self.control.is_none() {
            return Ok(());
        }
        let mut clip_items = Vec::new();
        if let Some(clip_rx) = &mut self.clip_rx {
            while let Ok(item) = clip_rx.try_recv() {
                clip_items.push(item);
            }
        }
        for item in clip_items {
            if server.store.state().settings.allow_clipboard {
                match item {
                    OutboundClipboard::Text(text) => {
                        let _ = self.send_control(json!({"type": "clipboard", "text": text}));
                    }
                    OutboundClipboard::ImagePng(png) => {
                        self.send_image_clipboard_chunks(&png)?;
                    }
                }
            }
        }
        let mut async_msgs = Vec::new();
        while let Ok(msg) = self.async_control_rx.try_recv() {
            async_msgs.push(msg);
        }
        for msg in async_msgs {
            self.send_control(msg)?;
        }
        let mut term_events = Vec::new();
        while let Ok(ev) = self.terminal_events_rx.try_recv() {
            term_events.push(ev);
        }
        for (term_id, event) in term_events {
            match event {
                TerminalEvent::Ready => {
                    self.send_terminal_status(term_id, TerminalStatusKind::Ready, None)?
                }
                TerminalEvent::Failed => self.send_terminal_status(
                    term_id,
                    TerminalStatusKind::Rejected,
                    Some("电脑端终端启动失败"),
                )?,
                TerminalEvent::Closed => self.send_terminal_status(
                    term_id,
                    TerminalStatusKind::Closed,
                    Some("电脑端终端进程已退出"),
                )?,
                TerminalEvent::Output(bytes) => {
                    if self.outbound_control.len() < 128 {
                        self.send_control(json!({
                            "type": "terminal_data",
                            "term_id": term_id,
                            "data_b64": STANDARD.encode(bytes),
                        }))?;
                    }
                }
            }
        }
        self.reap_terminals(server)?;
        if let Some(report) = self.mic_uplink.poll_state() {
            self.send_mic_report(report)?;
        }
        if !server.store.state().settings.allow_file_transfer {
            if let Some(job) = self.file_download.take() {
                self.send_typed_control(
                    "file_complete",
                    &file_failure(job.transfer_id, "电脑端已关闭文件传输".into()),
                )?;
            }
        } else {
            while self.outbound_control.len() < 8 {
                let Some(job) = self.file_download.as_mut() else {
                    break;
                };
                match job.next_message() {
                    Ok(Some(payload)) => {
                        if let Ok((mtype, mbody)) = decode_control_payload(&payload) {
                            match mtype {
                                ControlMsgType::FileChunk => {
                                    if let Ok(chunk) = serde_json::from_slice::<FileChunkMsg>(mbody) {
                                        self.send_typed_control("file_chunk", &chunk)?;
                                    }
                                }
                                ControlMsgType::FileComplete => {
                                    if let Ok(done) = serde_json::from_slice::<FileCompleteMsg>(mbody)
                                    {
                                        self.file_download = None;
                                        self.send_typed_control("file_complete", &done)?;
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        self.file_download = None;
                        break;
                    }
                }
            }
        }
        if now.duration_since(self.last_host_state_poll) >= Duration::from_secs(2) {
            self.last_host_state_poll = now;
            self.maybe_send_host_state(server, false)?;
        }
        Ok(())
    }

    fn send_image_clipboard_chunks(&mut self, png: &[u8]) -> Result<()> {
        if png.is_empty() || png.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            return Ok(());
        }
        let id = Uuid::new_v4().simple().to_string();
        let total = png.len().div_ceil(IMAGE_CLIPBOARD_CHUNK_BYTES);
        for (index, chunk) in png.chunks(IMAGE_CLIPBOARD_CHUNK_BYTES).enumerate() {
            self.send_control(json!({
                "type": "image_clipboard",
                "id": id,
                "index": index,
                "total": total,
                "data_b64": STANDARD.encode(chunk),
            }))?;
        }
        Ok(())
    }

    fn open_terminal(&mut self, server: &Arc<HostServer>, request: TerminalOpenMsg) -> Result<()> {
        let id = request.term_id;
        self.reap_terminals(server)?;
        let Some(epoch) = server.store.terminal_epoch_if_allowed() else {
            return self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端未允许远程终端"),
            );
        };
        if self.terminals.contains_key(&id) {
            return Ok(());
        }
        let Some(permit) = server.try_acquire_terminal_slot() else {
            return self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端终端仍在使用或关闭，请稍后重试"),
            );
        };
        let store = server.store.clone();
        let allowed = move || store.terminal_epoch_if_allowed() == Some(epoch);
        let tx = self.terminal_events_tx.clone();
        match TerminalWorker::start(request, epoch, permit, allowed, move |event| {
            let _ = tx.try_send((id, event));
        }) {
            Ok(worker) => {
                self.terminals.insert(id, worker);
                Ok(())
            }
            Err(_) => self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端终端启动失败"),
            ),
        }
    }

    fn submit_terminal(
        &mut self,
        server: &HostServer,
        id: u32,
        command: TerminalCommand,
    ) -> Result<()> {
        let epoch = server.store.terminal_epoch_if_allowed();
        if let Some(worker) = self.terminals.get(&id) {
            if Some(worker.epoch) == epoch && !worker.submit(command) {
                self.send_terminal_status(
                    id,
                    TerminalStatusKind::Busy,
                    Some("终端正在处理输入，请稍后重试"),
                )?;
            }
        }
        Ok(())
    }

    fn reap_terminals(&mut self, server: &HostServer) -> Result<()> {
        let epoch = server.store.terminal_epoch_if_allowed();
        let mut closed_ids = Vec::new();
        self.terminals.retain(|id, worker| {
            if Some(worker.epoch) != epoch {
                closed_ids.push(*id);
                false
            } else {
                worker.completion.has_changed().is_ok()
            }
        });
        for id in closed_ids {
            self.send_terminal_status(
                id,
                TerminalStatusKind::Closed,
                Some("电脑端已撤回远程终端权限"),
            )?;
        }
        Ok(())
    }

    fn send_terminal_status(
        &mut self,
        term_id: u32,
        state: TerminalStatusKind,
        message: Option<&str>,
    ) -> Result<()> {
        self.send_typed_control(
            "terminal_status",
            &TerminalStatusMsg {
                term_id,
                state,
                message: message.map(str::to_owned),
            },
        )
    }

    fn send_mic_report(&mut self, report: MicUplinkReport) -> Result<()> {
        match report {
            MicUplinkReport::Status(status) => self.send_typed_control("mic_status", &status),
            MicUplinkReport::LegacyNotice { code, message } => self.send_notice(&code, &message),
        }
    }

    fn send_notice(&mut self, code: &str, message: &str) -> Result<()> {
        self.send_control(json!({"type": "notice", "code": code, "message": message}))
    }

    fn maybe_send_host_state(&mut self, server: &HostServer, force: bool) -> Result<()> {
        let state = server.build_host_state_sync();
        if !state.mic_passthrough {
            if let Some(report) = self.mic_uplink.disable_if_active() {
                self.send_mic_report(report)?;
            }
        }
        let encoded = serde_json::to_vec(&state)?;
        if !force && self.last_host_state_json.as_ref() == Some(&encoded) {
            return Ok(());
        }
        self.last_host_state_json = Some(encoded);
        self.send_typed_control("host_state", &state)
    }

    fn send_typed_control<T: Serialize>(&mut self, msg_type: &str, payload: &T) -> Result<()> {
        let mut value = serde_json::to_value(payload)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("type".into(), json!(msg_type));
        }
        self.send_control(value)
    }

    fn cleanup_resources(&mut self, server: &HostServer) -> bool {
        if self.cleaned {
            return true;
        }
        self.cleaned = true;
        self.clip_stop.store(true, Ordering::Release);
        self.file_download = None;
        self.file_manager = FileTransferManager::new();
        self.terminals.clear();
        self.mic_uplink.renderer.take();
        if let Some(mut worker) = self.capture.take() {
            worker.stop_and_join();
        }
        disable_privacy_curtain();
        let output_restored = lumadesk_audio::mute::restore_original_audio_endpoint();
        let mic_restored = lumadesk_audio::mute::restore_original_mic_endpoint();
        if server.store.state().settings.lock_on_disconnect {
            let _ = lock_workstation();
        }
        output_restored && mic_restored
    }

    fn flush_outbound_control(&mut self) -> Result<()> {
        let Some(id) = self.control else {
            return Ok(());
        };
        while let Some(front) = self.outbound_control.front() {
            let bytes = serde_json::to_vec(front)?;
            if self.peer.write_channel(id, false, &bytes)? {
                self.outbound_control.pop_front();
            } else {
                break;
            }
        }
        Ok(())
    }

    fn send_control(&mut self, value: Value) -> Result<()> {
        let _ = self.control.context("缺少控制通道")?;
        if self.outbound_control.len() >= 512 {
            anyhow::bail!("控制通道缓冲区已满");
        }
        self.outbound_control.push_back(value);
        self.flush_outbound_control()
    }

    fn input(&self, events: Vec<InputEvent>) {
        if events.len() <= 64 {
            self.capture_command(CaptureCommand::Input(events));
        }
    }

    fn capture_command(&self, command: CaptureCommand) {
        if let Some(capture) = &self.capture {
            capture.command(command);
        }
    }

    fn update_bitrate(&self) {
        let is_relayed = matches!(
            self.selected_route,
            Some((CandidateKind::Relayed, _)) | Some((_, CandidateKind::Relayed))
        );
        let floor = if is_relayed {
            self.bitrate_limit.min(1_500)
        } else {
            self.bitrate_limit.min(3_500)
        };
        let bitrate = self
            .estimate_kbps
            .unwrap_or(self.bitrate_limit)
            .clamp(floor.max(500), self.bitrate_limit.max(500));
        self.capture_command(CaptureCommand::Bitrate(bitrate));
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        self.clip_stop.store(true, Ordering::Release);
        self.file_download = None;
        self.terminals.clear();
        self.mic_uplink.renderer.take();
        if !self.cleaned {
            if let Some(mut worker) = self.capture.take() {
                worker.stop_and_join();
            }
            disable_privacy_curtain();
            let _ = lumadesk_audio::mute::restore_original_audio_endpoint();
            let _ = lumadesk_audio::mute::restore_original_mic_endpoint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_clipboard_assembler_reassembles_and_rejects_oversized_or_bad_chunks() {
        let mut assembler = ImageClipboardAssembler::default();
        let data = vec![0x89u8; IMAGE_CLIPBOARD_CHUNK_BYTES + 512];
        let total = data.len().div_ceil(IMAGE_CLIPBOARD_CHUNK_BYTES);
        assert_eq!(total, 2);

        let chunk0 = STANDARD.encode(&data[..IMAGE_CLIPBOARD_CHUNK_BYTES]);
        let chunk1 = STANDARD.encode(&data[IMAGE_CLIPBOARD_CHUNK_BYTES..]);

        // Out-of-order chunks assemble properly once complete.
        assert!(assembler.push("img-1".into(), 1, 2, &chunk1).is_none());
        let restored = assembler.push("img-1".into(), 0, 2, &chunk0).unwrap();
        assert_eq!(restored, data);

        // New id resets partial previous transfer safely; invalid indices are dropped.
        assert!(assembler.push("img-2".into(), 0, 2, &chunk0).is_none());
        assert!(assembler.push("img-3".into(), 2, 2, &chunk0).is_none());
        assert!(assembler.push("img-4".into(), 0, 65, &chunk0).is_none());
    }

    #[test]
    fn webrtc_control_deserializes_all_module4_commands() {
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"disconnect"}"#),
            Ok(Control::Disconnect)
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(
                r#"{"type":"file_upload_init","transfer_id":"t1","file_name":"a.txt","target_dir":null,"total_size":10,"offset":0}"#
            ),
            Ok(Control::FileUploadInit { .. })
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(
                r#"{"type":"terminal_open","term_id":1,"cols":80,"rows":24,"shell":"powershell"}"#
            ),
            Ok(Control::TerminalOpen { term_id: 1, cols: 80, rows: 24, .. })
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(
                r#"{"type":"mic_audio","generation":2,"packet_b64":"AAAA"}"#
            ),
            Ok(Control::MicAudio { generation: 2, .. })
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"mic_stop","generation":2}"#),
            Ok(Control::MicStop { generation: 2 })
        ));
    }

    #[test]
    fn cleanup_resources_stops_watchers_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("strata-gs-clean-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("host_config.json");
        let server = Arc::new(HostServer::new(lumadesk_net::state::HostStateStore::load_or_create(&path)));

        let mut client = strata_core::rtc::Peer::new(Instant::now(), false);
        let offer = client.offer(strata_core::rtc::Direction::RecvOnly).unwrap();
        let (mut host, _) = HostSession::new(&server, "peer-1".into(), "sess-clean".into(), &offer).unwrap();

        assert!(!host.cleaned);
        assert!(!host.clip_stop.load(Ordering::Acquire));
        let restored = host.cleanup_resources(&server);
        assert!(host.cleaned);
        assert!(host.clip_stop.load(Ordering::Acquire));
        // Second call is idempotent.
        assert!(host.cleanup_resources(&server));
        let _ = restored;

        drop(host);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
