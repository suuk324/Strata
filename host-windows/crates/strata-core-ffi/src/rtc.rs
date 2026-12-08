use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use lumadesk_proto::stun::{build_stun_binding_request, parse_stun_binding_response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use socket2::{Domain, Protocol, Socket, Type};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{GroupHubClient, HubCommand, HubEvent};
use strata_core::rtc::{
    Candidate, CandidateKind, ChannelId, Codec, Direction, Event, Output, Peer, CONTROL, INPUT,
};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::{insert_card, turn, Command, Sink};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Signal {
    Prepare,
    IceServers {
        servers: Vec<IceServer>,
    },
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    Candidate {
        candidate: String,
        username_fragment: Option<String>,
    },
    Restart {
        sdp: String,
    },
    Close,
    Reject {
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
struct IceServer {
    urls: Vec<String>,
    username: Option<String>,
    credential: Option<String>,
}

struct Session {
    target: String,
    hevc: bool,
    width: u32,
    height: u32,
    id: String,
    peer: Peer,
    bases: Vec<SocketAddr>,
    control: Option<ChannelId>,
    input: Option<ChannelId>,
    challenge: Option<[u8; 32]>,
    authenticated: bool,
    waiting_answer: bool,
    restart_pending: bool,
    refresh_candidates: bool,
    deadline: Option<Instant>,
    stun: Option<StunProbe>,
    relay: Option<turn::Relay>,
    control_queue: VecDeque<Vec<u8>>,
    stats: std::collections::HashMap<strata_core::rtc::Mid, (u64, Instant)>,
    started: Instant,
    connected: bool,
    pending_relay_candidate: Option<Candidate>,
    video_mid: Option<strata_core::rtc::Mid>,
    got_answer: bool,
    got_ice_servers: bool,
    sent_srflx: bool,
    sent_relay: bool,
    udp_rx: u32,
    udp_tx_err: u32,
}

impl Session {
    fn new(target: String, hevc: bool) -> Self {
        Self {
            target,
            hevc,
            width: 0,
            height: 0,
            id: Uuid::new_v4().to_string(),
            peer: Peer::new(Instant::now(), true),
            bases: Vec::new(),
            control: None,
            input: None,
            challenge: None,
            authenticated: false,
            waiting_answer: true,
            restart_pending: false,
            refresh_candidates: false,
            deadline: Some(Instant::now() + Duration::from_secs(20)),
            stun: None,
            relay: None,
            control_queue: VecDeque::new(),
            stats: Default::default(),
            started: Instant::now(),
            connected: false,
            pending_relay_candidate: None,
            video_mid: None,
            got_answer: false,
            got_ice_servers: false,
            sent_srflx: false,
            sent_relay: false,
            udp_rx: 0,
            udp_tx_err: 0,
        }
    }

    fn gather(
        &mut self,
        port_v4: u16,
        port_v6: Option<u16>,
        link: &Link<'_>,
        trickle_hosts: bool,
    ) -> Result<()> {
        self.bases = if_addrs::get_if_addrs()?
            .iter()
            .map(|iface| iface.ip())
            .filter_map(|ip| match ip {
                IpAddr::V4(v4)
                    if !v4.is_unspecified()
                        && !v4.is_link_local()
                        && !(v4.octets()[0] == 192
                            && v4.octets()[1] == 0
                            && v4.octets()[2] == 0)
                        && !(v4.octets()[0] == 198
                            && (v4.octets()[1] == 18 || v4.octets()[1] == 19)) =>
                {
                    Some(SocketAddr::new(IpAddr::V4(v4), port_v4))
                }
                IpAddr::V6(v6)
                    if v6.is_loopback() || (v6.segments()[0] & 0xe000) == 0x2000 =>
                {
                    port_v6.map(|p6| SocketAddr::new(IpAddr::V6(v6), p6))
                }
                _ => None,
            })
            .collect();
        self.bases.sort();
        self.bases.dedup();
        self.stun = Some(StunProbe::new());
        for &base in &self.bases {
            let candidate = Candidate::host(base, "udp")?;
            self.peer.add_local(candidate.clone());
            if trickle_hosts && !base.ip().is_loopback() {
                link.send(
                    self,
                    Signal::Candidate {
                        candidate: candidate.to_sdp_string(),
                        username_fragment: None,
                    },
                )?;
            }
        }
        Ok(())
    }

    fn restart(&mut self, link: &Link<'_>) -> Result<()> {
        self.restart_pending = true;
        if self.waiting_answer || !self.authenticated {
            return Ok(());
        }
        let sdp = self.peer.restart_with_candidates(false)?;
        link.send(self, Signal::Restart { sdp })?;
        self.refresh_candidates = true;
        self.started = Instant::now();
        self.connected = false;
        self.pending_relay_candidate = None;
        self.stun = None;
        self.waiting_answer = true;
        self.restart_pending = false;
        self.deadline = Some(Instant::now() + Duration::from_secs(30));
        link.sink.state("reconnecting", None);
        Ok(())
    }

    fn signal(
        &mut self,
        signal: Signal,
        port_v4: u16,
        port_v6: Option<u16>,
        link: &Link<'_>,
    ) -> Result<()> {
        match signal {
            Signal::IceServers { servers } if self.relay.is_none() => {
                self.got_ice_servers = true;
                self.relay = servers.into_iter().find_map(|server| {
                    if !server
                        .urls
                        .iter()
                        .any(|url| url == "turns:turn.cloudflare.com:443?transport=tcp")
                    {
                        return None;
                    }
                    Some(turn::Relay::start(server.username?, server.credential?))
                });
            }
            Signal::Answer { sdp } if self.waiting_answer => {
                self.peer.accept_answer(&sdp)?;
                self.waiting_answer = false;
                self.got_answer = true;
                if self.refresh_candidates {
                    self.refresh_candidates = false;
                    self.relay = None;
                    self.gather(port_v4, port_v6, link, true)?;
                    link.send(self, Signal::Prepare)?;
                }
            }
            Signal::Candidate {
                candidate,
                username_fragment,
            } => {
                let mut candidate = Candidate::from_sdp_string(&candidate)?;
                if let Some(ufrag) = username_fragment {
                    candidate.set_ufrag(&ufrag);
                }
                self.peer.add_remote(candidate);
            }
            Signal::Reject { message } => anyhow::bail!("{message}"),
            Signal::Close => anyhow::bail!("host closed the session"),
            _ => {}
        }
        Ok(())
    }

    fn receive(&mut self, from: SocketAddr, data: &[u8], link: &Link<'_>) -> Result<()> {
        self.udp_rx = self.udp_rx.saturating_add(1);
        if let Some(probe) = self.stun.as_mut() {
            if let Some(base) = probe.resolve_response(from, data) {
                if let Ok(mapped) = parse_stun_binding_response(data, Some(&probe.transaction)) {
                    self.stun = None;
                    if mapped != base && mapped.is_ipv4() == base.is_ipv4() {
                        let candidate = Candidate::server_reflexive(mapped, base, "udp")?;
                        if self.peer.add_local(candidate.clone()) {
                            self.sent_srflx = true;
                            link.send(
                                self,
                                Signal::Candidate {
                                    candidate: candidate.to_sdp_string(),
                                    username_fragment: None,
                                },
                            )?;
                        }
                    }
                    return Ok(());
                }
            }
        }
        for &base in &self.bases {
            if base.is_ipv4() == from.is_ipv4()
                && self
                    .peer
                    .receive(Instant::now(), from, base, data)
                    .unwrap_or(false)
            {
                break;
            }
        }
        Ok(())
    }

    async fn poll_outputs(&mut self, sockets: &DualUdp, link: &Link<'_>) -> Result<Instant> {
        self.flush_control_queue()?;
        let mut next = Instant::now() + Duration::from_millis(10);
        for _ in 0..2048 {
            match self.peer.poll()? {
                Output::Timeout(at) => {
                    next = at;
                    break;
                }
                Output::Transmit(tx) => {
                    if let Some(relay) = self
                        .relay
                        .as_ref()
                        .filter(|relay| relay.address == Some(tx.source))
                    {
                        relay.send(tx.destination, &tx.contents);
                    } else if self.bases.contains(&tx.source) {
                        if sockets.send_to(&tx.contents, tx.destination).await.is_err() {
                            self.udp_tx_err = self.udp_tx_err.saturating_add(1);
                        }
                    }
                }
                Output::Event(event) => self.event(event, link)?,
            }
        }
        Ok(next)
    }

    async fn tick(&mut self, sockets: &DualUdp, link: &Link<'_>) -> Result<Instant> {
        ensure!(
            self.deadline
                .is_none_or(|deadline| Instant::now() < deadline),
            "WebRTC timeout (ans={}, ice={}, srflx={}, relay={}, rx={}, tx_err={})",
            self.got_answer as u8,
            self.got_ice_servers as u8,
            self.sent_srflx as u8,
            self.sent_relay as u8,
            self.udp_rx,
            self.udp_tx_err
        );
        if self.restart_pending {
            self.restart(link)?;
        }
        if let Some(probe) = &mut self.stun {
            probe.tick(sockets, &self.bases).await;
        }
        if let Some(relay) = &mut self.relay {
            for _ in 0..128 {
                match relay.incoming.try_recv() {
                    Ok(turn::Event::Allocated(address)) => {
                        relay.address = Some(address);
                        if let Some(base) = self.bases.iter().find(|base| {
                            base.is_ipv4() == address.is_ipv4() && !base.ip().is_loopback()
                        }) {
                            self.pending_relay_candidate =
                                Some(Candidate::relayed(address, *base, "udp")?);
                        }
                    }
                    Ok(turn::Event::Packet(from, bytes)) => {
                        if let Some(address) = relay.address {
                            let _ = self.peer.receive(Instant::now(), from, address, &bytes);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        // Direct-first 1.5s head start: keep TURN pre-warmed, only advertise Relay
        // if direct Host/Srflx P2P has not connected within 1.5s.
        if !self.connected && self.started.elapsed() >= Duration::from_millis(1500) {
            if let Some(candidate) = self.pending_relay_candidate.take() {
                if self.peer.add_local(candidate.clone()) {
                    self.sent_relay = true;
                    link.send(
                        self,
                        Signal::Candidate {
                            candidate: candidate.to_sdp_string(),
                            username_fragment: None,
                        },
                    )?;
                }
            }
        }
        self.peer.timeout(Instant::now())?;
        self.poll_outputs(sockets, link).await
    }

    fn event(&mut self, event: Event, link: &Link<'_>) -> Result<()> {
        let sink = link.sink;
        if let Some(route) = self.peer.route(&event).filter(|_| self.authenticated) {
            let kind = |kind| match kind {
                CandidateKind::Host => "host",
                CandidateKind::ServerReflexive => "srflx",
                CandidateKind::PeerReflexive => "prflx",
                CandidateKind::Relayed => "relay",
            };
            sink.event(
                3,
                json!({"local":kind(route.local),"remote":kind(route.remote),
                "rtt_ms":route.rtt.map(|rtt| rtt.as_secs_f64() * 1000.0)})
                .to_string()
                .as_bytes(),
            );
        }
        match event {
            Event::Connected => {
                self.connected = true;
                sink.state("authenticating", None);
            }
            Event::IceConnectionStateChange(state)
                if self.authenticated && state.is_disconnected() =>
            {
                self.connected = false;
                self.deadline = Some(Instant::now() + Duration::from_secs(30));
                sink.state("reconnecting", None);
            }
            Event::IceConnectionStateChange(state)
                if self.authenticated && state.is_connected() =>
            {
                self.connected = true;
                self.deadline = None;
                sink.state("connected", None);
            }
            Event::ChannelOpen(id, label) if label == INPUT => self.input = Some(id),
            Event::ChannelOpen(id, label) if label == CONTROL => self.control = Some(id),
            Event::ChannelClose(id) if self.control == Some(id) => {
                anyhow::bail!("control channel closed")
            }
            Event::ChannelData(data) if self.control == Some(data.id) => {
                if self.authenticated {
                    if let Ok(value) = serde_json::from_slice::<Value>(&data.data) {
                        if value["type"] == "format" {
                            self.width = value["width"]
                                .as_u64()
                                .and_then(|w| u32::try_from(w).ok())
                                .unwrap_or(0);
                            self.height = value["height"]
                                .as_u64()
                                .and_then(|h| u32::try_from(h).ok())
                                .unwrap_or(0);
                        }
                    }
                    sink.event(4, &data.data);
                } else {
                    let value: Value = serde_json::from_slice(&data.data)?;
                    match value["type"].as_str() {
                        Some("challenge") => {
                            let challenge: [u8; 32] = URL_SAFE_NO_PAD
                                .decode(
                                    value["challenge"]
                                        .as_str()
                                        .context("missing group challenge")?,
                                )?
                                .try_into()
                                .ok()
                                .context("invalid group challenge")?;
                            let proof =
                                link.secret
                                    .proof(link.local, &self.target, &self.id, &challenge);
                            self.challenge = Some(challenge);
                            self.send(
                                true,
                                json!({"type":"auth","proof":URL_SAFE_NO_PAD.encode(proof),"codec":if self.hevc {"hevc"} else {"h264"}})
                                    .to_string()
                                    .as_bytes(),
                            )?;
                        }
                        Some("authenticated") => {
                            let proof = URL_SAFE_NO_PAD
                                .decode(value["proof"].as_str().context("missing group proof")?)?;
                            let challenge =
                                self.challenge.take().context("unsolicited group proof")?;
                            ensure!(
                                link.secret.verify_proof(
                                    &self.target,
                                    link.local,
                                    &self.id,
                                    &challenge,
                                    &proof
                                ),
                                "host group proof failed"
                            );
                            self.authenticated = true;
                            self.deadline = None;
                            sink.state("connected", None);
                        }
                        _ => {}
                    }
                }
            }
            Event::ChannelData(data) if self.input == Some(data.id) && self.authenticated => {
                sink.event(6, &data.data);
            }
            Event::MediaData(data) if self.authenticated => match data.params.spec().codec {
                Codec::H264 | Codec::H265 => {
                    self.video_mid = Some(data.mid);
                    if let Some(callback) = sink.callbacks.video {
                        let codec = if data.params.spec().codec == Codec::H264 {
                            264
                        } else {
                            265
                        };
                        callback(
                            sink.context as _,
                            data.data.as_ptr(),
                            data.data.len(),
                            codec,
                            data.is_keyframe().into(),
                            data.time.as_micros(),
                            self.width,
                            self.height,
                        );
                    }
                }
                Codec::Opus => {
                    if let Some(callback) = sink.callbacks.audio {
                        callback(sink.context as _, data.data.as_ptr(), data.data.len());
                    }
                }
                _ => {}
            },
            Event::MediaIngressStats(stats)
                if self.authenticated && self.video_mid == Some(stats.mid) =>
            {
                if let Some((bytes, timestamp)) = self
                    .stats
                    .get(&stats.mid)
                    .copied()
                    .filter(|(bytes, time)| stats.bytes >= *bytes && stats.timestamp > *time)
                {
                    let kbps = (stats.bytes - bytes) as f64 * 0.008
                        / (stats.timestamp - timestamp).as_secs_f64();
                    sink.event(
                        5,
                        json!({"kbps":kbps,"loss":stats.loss.unwrap_or(0.0)})
                            .to_string()
                            .as_bytes(),
                    );
                }
                self.stats.insert(stats.mid, (stats.bytes, stats.timestamp));
            }
            _ => {}
        }
        Ok(())
    }

    fn flush_control_queue(&mut self) -> Result<()> {
        let Some(channel) = self.control else {
            return Ok(());
        };
        while let Some(front) = self.control_queue.front() {
            if self.peer.write_channel(channel, false, front)? {
                self.control_queue.pop_front();
            } else {
                break;
            }
        }
        Ok(())
    }

    fn send(&mut self, control: bool, bytes: &[u8]) -> Result<()> {
        let channel = if control { self.control } else { self.input };
        let channel = channel.context("data channel not open")?;
        if control {
            ensure!(self.control_queue.len() < 512, "data channel buffer full");
            self.control_queue.push_back(bytes.to_vec());
            self.flush_control_queue()?;
            return Ok(());
        }
        ensure!(
            self.peer.write_channel(channel, false, bytes)?,
            "data channel buffer full"
        );
        Ok(())
    }
}

struct DualUdp {
    v4: UdpSocket,
    port_v4: u16,
    v6: Option<UdpSocket>,
    port_v6: Option<u16>,
}

impl DualUdp {
    /// Uses separate native `AF_INET` and `AF_INET6 (IPV6_V6ONLY=1)` UDP sockets
    /// so iOS cellular CLAT (464XLAT) never black-holes `::ffff:` mapped sends.
    fn bind() -> Result<Self> {
        let s4 = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s4.set_nonblocking(true)?;
        s4.bind(&SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0).into())?;
        let v4 = UdpSocket::from_std(s4.into())?;
        let port_v4 = v4.local_addr()?.port();

        let (v6, port_v6) = (|| -> Result<(UdpSocket, u16)> {
            let s6 = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
            s6.set_only_v6(true)?;
            s6.set_nonblocking(true)?;
            s6.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0).into())?;
            let sock = UdpSocket::from_std(s6.into())?;
            let port = sock.local_addr()?.port();
            Ok((sock, port))
        })()
        .map(|(s, p)| (Some(s), Some(p)))
        .unwrap_or((None, None));

        Ok(Self {
            v4,
            port_v4,
            v6,
            port_v6,
        })
    }

    async fn send_to(&self, data: &[u8], dst: SocketAddr) -> std::io::Result<usize> {
        match dst {
            SocketAddr::V4(_) => self.v4.send_to(data, dst).await,
            SocketAddr::V6(_) => match &self.v6 {
                Some(v6) => v6.send_to(data, dst).await,
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "IPv6 UDP socket unavailable",
                )),
            },
        }
    }
}

async fn recv_v6(
    socket: &Option<UdpSocket>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match socket {
        Some(v6) => v6.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun.douyucdn.cn:18000",
    "stun.hitv.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.miwifi.com:3478",
    "stun.l.google.com:19302",
];

struct StunProbe {
    packet: [u8; 20],
    transaction: [u8; 12],
    dns: tokio::task::JoinHandle<Vec<SocketAddr>>,
    targets: Vec<(SocketAddr, SocketAddr)>,
    next_send: Instant,
    attempts: u8,
}

impl StunProbe {
    fn new() -> Self {
        let (packet, transaction) = build_stun_binding_request();
        let dns = tokio::spawn(async {
            let mut tasks = Vec::with_capacity(DEFAULT_STUN_SERVERS.len());
            for &host in DEFAULT_STUN_SERVERS {
                tasks.push(tokio::spawn(async move {
                    tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host(host))
                        .await
                        .ok()?
                        .ok()?
                        .find(SocketAddr::is_ipv4)
                }));
            }
            let mut addrs = Vec::new();
            for task in tasks {
                if let Ok(Some(v4)) = task.await {
                    if !addrs.contains(&v4) {
                        addrs.push(v4);
                    }
                }
            }
            addrs
        });
        Self {
            packet,
            transaction,
            dns,
            targets: Vec::new(),
            next_send: Instant::now(),
            attempts: 0,
        }
    }

    async fn tick(&mut self, sockets: &DualUdp, bases: &[SocketAddr]) {
        if self.attempts == 0 && self.dns.is_finished() {
            let fallback_v4 = bases
                .iter()
                .copied()
                .find(|base| base.is_ipv4() && !base.ip().is_loopback());
            if let Ok(servers) = (&mut self.dns).await {
                for server in servers {
                    let base = std::net::UdpSocket::bind("0.0.0.0:0")
                        .ok()
                        .and_then(|route| {
                            route.connect(server).ok()?;
                            let ip = route.local_addr().ok()?.ip();
                            bases.iter().copied().find(|base| base.ip() == ip)
                        })
                        .or(fallback_v4);
                    if let Some(base) = base {
                        self.targets.push((server, base));
                    }
                }
            }
            if self.targets.is_empty() {
                self.attempts = 6;
            }
        }
        if self.attempts < 6 && Instant::now() >= self.next_send && !self.targets.is_empty() {
            for &(server, _) in &self.targets {
                let _ = sockets.send_to(&self.packet, server).await;
            }
            self.attempts += 1;
            self.next_send = Instant::now() + Duration::from_millis(200 << self.attempts.min(3));
        }
    }

    fn resolve_response(&self, from: SocketAddr, data: &[u8]) -> Option<SocketAddr> {
        if data.get(8..20) != Some(self.transaction.as_slice()) {
            return None;
        }
        if let Some((_, base)) = self.targets.iter().find(|(server, _)| *server == from) {
            return Some(*base);
        }
        self.targets.first().map(|(_, base)| *base)
    }
}

impl Drop for StunProbe {
    fn drop(&mut self) {
        self.dns.abort();
    }
}

struct Link<'a> {
    secret: &'a GroupSecret,
    local: &'a str,
    sink: Sink,
    out: mpsc::Sender<HubCommand>,
}

impl Link<'_> {
    fn send(&self, session: &Session, signal: Signal) -> Result<()> {
        let context = EnvelopeContext::Signal {
            sender: self.local,
            recipient: &session.target,
            session: &session.id,
        };
        self.out
            .try_send(HubCommand::RtcSignal {
                target_device_id: session.target.clone(),
                session_id: session.id.clone(),
                ciphertext: self.secret.seal(&context, &signal)?,
            })
            .context("signaling queue unavailable")
    }
}

pub(super) async fn run(
    hub: GroupHubClient,
    secret: GroupSecret,
    local: String,
    sink: Sink,
    mut commands: mpsc::Receiver<Command>,
    mut stop: oneshot::Receiver<()>,
) {
    let sockets = match DualUdp::bind() {
        Ok(sockets) => sockets,
        Err(error) => {
            sink.state("failed", Some(&error.to_string()));
            return;
        }
    };
    let port_v4 = sockets.port_v4;
    let port_v6 = sockets.port_v6;
    let (out, outgoing) = mpsc::channel(128);
    let (incoming, mut events) = mpsc::channel(128);
    let hub_task = tokio::spawn(hub.run(outgoing, incoming));
    let link = Link {
        secret: &secret,
        local: &local,
        sink,
        out,
    };
    let mut devices = BTreeMap::new();
    let mut active: Option<Session> = None;
    let mut packets_v4 = vec![0; 65536];
    let mut packets_v6 = vec![0; 65536];
    let mut next_wake = Instant::now() + Duration::from_millis(10);
    loop {
        let wake_at = tokio::time::Instant::from_std(
            next_wake.min(Instant::now() + Duration::from_millis(10)),
        );
        let result = tokio::select! {
            _ = &mut stop => break,
            command = commands.recv() => match command {
                None => break,
                Some(Command::Connect { target, hevc }) => {
                    if let Some(old) = active.take() {
                        let _ = link.send(&old, Signal::Close);
                    }
                    sink.state("connecting", None);
                    let mut session = Session::new(target, hevc);
                    // Add local host candidates BEFORE generating the SDP Offer so str0m
                    // embeds them inside the single Offer message, keeping the initial
                    // MQTT burst to 2 messages (Prepare + Offer) well below EMQX's 10 msg/s limit.
                    let result = session
                        .gather(port_v4, port_v6, &link, false)
                        .and_then(|()| link.send(&session, Signal::Prepare))
                        .and_then(|()| session.peer.offer(Direction::RecvOnly))
                        .and_then(|sdp| link.send(&session, Signal::Offer { sdp }));
                    active = Some(session);
                    next_wake = Instant::now();
                    result
                }
                Some(Command::Disconnect) => {
                    if let Some(session) = active.take() {
                        let _ = link.send(&session, Signal::Close);
                    }
                    sink.state("closed", None);
                    Ok(())
                }
                Some(Command::Restart) => {
                    next_wake = Instant::now();
                    active.as_mut().map_or(Ok(()), |s| s.restart(&link))
                }
                Some(Command::Send { control, bytes }) => {
                    if let Some(session) = active.as_mut().filter(|s| s.authenticated) {
                        if let Err(error) = session.send(control, &bytes) {
                            if control { sink.event(7, json!({"message":error.to_string()}).to_string().as_bytes()); }
                        } else if let Ok(next) = session.poll_outputs(&sockets, &link).await {
                            next_wake = next;
                        }
                    }
                    Ok(())
                }
            },
            signal = events.recv() => {
                let Some(signal) = signal else { break; };
                if let HubEvent::RtcSignal { device_id, target_device_id, session_id, ciphertext } = signal {
                    if let Some(session) = active.as_mut().filter(|s| s.target == device_id && s.id == session_id && target_device_id == local) {
                        let context = EnvelopeContext::Signal { sender: &device_id, recipient: &local, session: &session_id };
                        let res = secret.open::<Signal>(&context, &ciphertext).map_or(Ok(()), |signal| session.signal(signal, port_v4, port_v6, &link));
                        if res.is_ok() {
                            if let Ok(next) = session.poll_outputs(&sockets, &link).await {
                                next_wake = next;
                            }
                        }
                        res
                    } else { Ok(()) }
                } else {
                    match signal {
                        HubEvent::Cards { cards } => {
                            devices.clear();
                            for card in cards { insert_card(&mut devices, &secret, card); }
                        }
                        HubEvent::CardUpdated(card) => insert_card(&mut devices, &secret, card),
                        HubEvent::CardRemoved { device_id } => { devices.remove(&device_id); }
                        HubEvent::Presence { device_id, online } => {
                            if let Some(device) = devices.get_mut(&device_id) { device.online = online; }
                        }
                        HubEvent::Disconnected => {
                            for device in devices.values_mut() { device.online = false; }
                        }
                        HubEvent::RtcSignal { .. } => unreachable!(),
                    }
                    if let Ok(snapshot) = serde_json::to_vec(&devices.values().collect::<Vec<_>>()) {
                        sink.event(1, &snapshot);
                    }
                    Ok(())
                }
            },
            packet = sockets.v4.recv_from(&mut packets_v4), if active.is_some() => match packet {
                Ok((len, source)) => {
                    let session = active.as_mut().unwrap();
                    let mut res = session.receive(source, &packets_v4[..len], &link);
                    for _ in 0..64 {
                        if res.is_err() { break; }
                        match sockets.v4.try_recv_from(&mut packets_v4) {
                            Ok((n, src)) => res = session.receive(src, &packets_v4[..n], &link),
                            Err(_) => break,
                        }
                    }
                    if res.is_ok() {
                        match session.poll_outputs(&sockets, &link).await {
                            Ok(next) => { next_wake = next; Ok(()) }
                            Err(e) => Err(e),
                        }
                    } else {
                        res
                    }
                }
                Err(_) => Ok(()),
            },
            packet = recv_v6(&sockets.v6, &mut packets_v6), if active.is_some() && sockets.v6.is_some() => match packet {
                Ok((len, source)) => {
                    let session = active.as_mut().unwrap();
                    let mut res = session.receive(source, &packets_v6[..len], &link);
                    if let Some(v6) = &sockets.v6 {
                        for _ in 0..64 {
                            if res.is_err() { break; }
                            match v6.try_recv_from(&mut packets_v6) {
                                Ok((n, src)) => res = session.receive(src, &packets_v6[..n], &link),
                                Err(_) => break,
                            }
                        }
                    }
                    if res.is_ok() {
                        match session.poll_outputs(&sockets, &link).await {
                            Ok(next) => { next_wake = next; Ok(()) }
                            Err(e) => Err(e),
                        }
                    } else {
                        res
                    }
                }
                Err(_) => Ok(()),
            },
            _ = tokio::time::sleep_until(wake_at), if active.is_some() => {
                match active.as_mut().unwrap().tick(&sockets, &link).await {
                    Ok(next) => { next_wake = next; Ok(()) }
                    Err(e) => Err(e),
                }
            },
        };
        if let Err(error) = result {
            if let Some(session) = active.take() {
                let _ = link.send(&session, Signal::Close);
            }
            sink.state("failed", Some(&error.to_string()));
        }
    }
    if let Some(session) = active {
        let _ = link.send(&session, Signal::Close);
        // Give the hub task a bounded opportunity to flush the close signal.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hub_task.abort();
}

#[cfg(test)]
mod tests;
