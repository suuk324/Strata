use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use lumadesk_net::discovery::collect_host_ip_inventory;
use lumadesk_net::server::{HostServer, WebRtcDatagram};
use lumadesk_proto::crypto::random_bytes;
use lumadesk_proto::media::InputEvent;
use serde::Deserialize;
use serde_json::{json, Value};
use strata_core::group::GroupSecret;
use strata_core::rtc::{
    BweKind, Candidate, CandidateKind, ChannelId, Codec, Event, MediaKind, MediaTime, Mid, Output,
    Peer, CONTROL, INPUT,
};
use strata_core::transport::{receive_relay, UdpSockets};

use crate::device_group::Signal;
use crate::group_capture::{CaptureCommand, CaptureFrame, CaptureWorker};

pub struct HostSession {
    pub remote: String,
    pub id: String,
    peer: Peer,
    started: Instant,
    challenge: [u8; 32],
    authenticated: bool,
    connected: bool,
    disconnected_since: Option<Instant>,
    control: Option<ChannelId>,
    input: Option<ChannelId>,
    media: HashMap<MediaKind, Mid>,
    capture: Option<CaptureWorker>,
    base_v4: Option<SocketAddr>,
    base_v6: Option<SocketAddr>,
    candidates: Vec<Candidate>,
    sockets: Option<UdpSockets>,
    next_gather: Instant,
    bitrate_limit: u32,
    estimate_kbps: Option<u32>,
    remote_candidates_count: usize,
    selected_route: Option<(CandidateKind, CandidateKind)>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Auth {
        proof: String,
        codec: Option<String>,
    },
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
    SendCtrlAltDel,
    HostMute {
        mute: bool,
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
        let mut host = Self {
            remote,
            id,
            peer: Peer::new(now, true),
            started: now,
            challenge: random_bytes(),
            authenticated: false,
            connected: false,
            disconnected_since: None,
            control: None,
            input: None,
            media: HashMap::new(),
            capture: None,
            base_v4: None,
            base_v6: None,
            candidates: Vec::new(),
            sockets: None,
            next_gather: now,
            bitrate_limit: settings.default_bitrate_kbps,
            estimate_kbps: None,
            remote_candidates_count: 0,
            selected_route: None,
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
                    self.peer.add_remote(candidate);
                }
            }
            Signal::Restart { sdp } if self.authenticated => {
                let sdp = self.peer.answer(&sdp)?;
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
        self.next_gather = now + Duration::from_secs(2);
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
        if let Some(relay) = server
            .live_turn_relay_addr()
            .and_then(|addr| addr.parse::<SocketAddr>().ok())
        {
            if let Some(base) = if relay.is_ipv4() { self.base_v4 } else { self.base_v6 } {
                found.extend(sockets.relayed(base.ip(), relay));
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

    pub async fn tick(
        &mut self,
        server: &Arc<HostServer>,
        secret: &GroupSecret,
        local: &str,
    ) -> Result<Vec<Signal>> {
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
        self.peer.timeout(now)?;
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
                    CaptureFrame::Control(value) => {
                        if let Some(control) = self.control {
                            let _ = self.peer.write_channel(
                                control,
                                false,
                                &serde_json::to_vec(&value)?,
                            );
                        }
                    }
                    CaptureFrame::Failed(error) => anyhow::bail!("{error}"),
                }
            }
        }
        for _ in 0..256 {
            match self.peer.poll()? {
                Output::Timeout(_) => break,
                Output::Transmit(tx) => {
                    let _ = server
                        .send_webrtc_datagram(tx.source, tx.destination, &tx.contents)
                        .await;
                }
                Output::Event(event) => self.event(event, server, secret, local)?,
            }
        }
        Ok(candidates)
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
                self.capture_command(CaptureCommand::SetClipboard(text))
            }
            Control::GetClipboard => self.capture_command(CaptureCommand::GetClipboard),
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
                self.capture_command(CaptureCommand::Privacy(mode));
            }
            Control::Lock => self.capture_command(CaptureCommand::Lock),
            Control::HostMute { mute } => self.capture_command(CaptureCommand::HostMute(mute)),
            Control::SendCtrlAltDel if server.store.settings().allow_input_control => {
                if !lumadesk_net::server::send_sas_via_service_pipe() {
                    self.send_control(json!({"type":"notice","message":"发送 Ctrl+Alt+Del 需要安装 Strata 系统服务"}))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn send_control(&mut self, value: Value) -> Result<()> {
        let id = self.control.context("缺少控制通道")?;
        ensure!(
            self.peer
                .write_channel(id, false, &serde_json::to_vec(&value)?)?,
            "控制通道缓冲区已满"
        );
        Ok(())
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
        let bitrate = self
            .estimate_kbps
            .unwrap_or(self.bitrate_limit)
            .min(self.bitrate_limit)
            .max(500);
        self.capture_command(CaptureCommand::Bitrate(bitrate));
    }
}
