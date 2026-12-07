use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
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
        }
    }

    fn gather(&mut self, port: u16, link: &Link<'_>) -> Result<()> {
        self.bases = if_addrs::get_if_addrs()?
            .iter()
            .map(|iface| iface.ip())
            .filter(|ip| match ip {
                IpAddr::V4(ip) => !ip.is_unspecified() && !ip.is_link_local(),
                IpAddr::V6(ip) => ip.is_loopback() || (ip.segments()[0] & 0xe000) == 0x2000,
            })
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        self.bases.sort();
        self.bases.dedup();
        self.stun = Some(StunProbe::new());
        for &base in &self.bases {
            let candidate = Candidate::host(base, "udp")?;
            self.peer.add_local(candidate.clone());
            link.send(
                self,
                Signal::Candidate {
                    candidate: candidate.to_sdp_string(),
                    username_fragment: None,
                },
            )?;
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
        self.stun = None;
        self.waiting_answer = true;
        self.restart_pending = false;
        self.deadline = Some(Instant::now() + Duration::from_secs(30));
        link.sink.state("reconnecting", None);
        Ok(())
    }

    fn signal(&mut self, signal: Signal, port: u16, link: &Link<'_>) -> Result<()> {
        match signal {
            Signal::IceServers { servers } if self.relay.is_none() => {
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
                if self.refresh_candidates {
                    self.refresh_candidates = false;
                    self.relay = None;
                    self.gather(port, link)?;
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
        if let Some(probe) = self.stun.as_mut() {
            if let Some(base) = probe.resolve_response(from, data) {
                if let Ok(mapped) = parse_stun_binding_response(data, Some(&probe.transaction)) {
                    self.stun = None;
                    if mapped != base && mapped.is_ipv4() == base.is_ipv4() {
                        let candidate = Candidate::server_reflexive(mapped, base, "udp")?;
                        if self.peer.add_local(candidate.clone()) {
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

    async fn tick(&mut self, socket: &UdpSocket, link: &Link<'_>) -> Result<()> {
        ensure!(
            self.deadline
                .is_none_or(|deadline| Instant::now() < deadline),
            "WebRTC timeout"
        );
        if self.restart_pending {
            self.restart(link)?;
        }
        if let Some(probe) = &mut self.stun {
            probe.tick(socket, &self.bases).await;
        }
        let mut candidate = None;
        if let Some(relay) = &mut self.relay {
            for _ in 0..128 {
                match relay.incoming.try_recv() {
                    Ok(turn::Event::Allocated(address)) => {
                        relay.address = Some(address);
                        if let Some(base) = self.bases.iter().find(|base| {
                            base.is_ipv4() == address.is_ipv4() && !base.ip().is_loopback()
                        }) {
                            candidate = Some(Candidate::relayed(address, *base, "udp")?);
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
        if let Some(candidate) = candidate {
            if self.peer.add_local(candidate.clone()) {
                link.send(
                    self,
                    Signal::Candidate {
                        candidate: candidate.to_sdp_string(),
                        username_fragment: None,
                    },
                )?;
            }
        }
        self.flush_control_queue()?;
        self.peer.timeout(Instant::now())?;
        for _ in 0..256 {
            match self.peer.poll()? {
                Output::Timeout(_) => break,
                Output::Transmit(tx) => {
                    if let Some(relay) = self
                        .relay
                        .as_ref()
                        .filter(|relay| relay.address == Some(tx.source))
                    {
                        relay.send(tx.destination, &tx.contents);
                    } else if self.bases.contains(&tx.source) {
                        let to = mapped_destination(tx.destination);
                        let _ = socket.send_to(&tx.contents, to).await;
                    }
                }
                Output::Event(event) => self.event(event, link)?,
            }
        }
        Ok(())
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
            Event::Connected => sink.state("authenticating", None),
            Event::IceConnectionStateChange(state)
                if self.authenticated && state.is_disconnected() =>
            {
                self.deadline = Some(Instant::now() + Duration::from_secs(30));
                sink.state("reconnecting", None);
            }
            Event::IceConnectionStateChange(state)
                if self.authenticated && state.is_connected() =>
            {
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
            Event::MediaIngressStats(stats) if self.authenticated => {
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
                        json!({"kbps":kbps,"loss":stats.loss})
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

fn mapped_destination(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V4(v4) => SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port()),
        v6 => v6,
    }
}

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun.miwifi.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.yy.com:3478",
    "stun.cloudflare.com:3478",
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

    async fn tick(&mut self, socket: &UdpSocket, bases: &[SocketAddr]) {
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
                let _ = socket
                    .send_to(&self.packet, mapped_destination(server))
                    .await;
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

fn bind() -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(false)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0).into())?;
    Ok(UdpSocket::from_std(socket.into())?)
}

pub(super) async fn run(
    hub: GroupHubClient,
    secret: GroupSecret,
    local: String,
    sink: Sink,
    mut commands: mpsc::Receiver<Command>,
    mut stop: oneshot::Receiver<()>,
) {
    let socket = match bind() {
        Ok(socket) => socket,
        Err(error) => {
            sink.state("failed", Some(&error.to_string()));
            return;
        }
    };
    let port = socket.local_addr().expect("bound UDP socket").port();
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
    let mut packets = vec![0; 65536];
    let mut timer = tokio::time::interval(Duration::from_millis(10));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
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
                    let result = session.peer.offer(Direction::RecvOnly)
                        .and_then(|sdp| link.send(&session, Signal::Offer { sdp }))
                        .and_then(|()| session.gather(port, &link))
                        .and_then(|()| link.send(&session, Signal::Prepare));
                    active = Some(session);
                    result
                }
                Some(Command::Disconnect) => {
                    if let Some(session) = active.take() {
                        let _ = link.send(&session, Signal::Close);
                    }
                    sink.state("closed", None);
                    Ok(())
                }
                Some(Command::Restart) => active.as_mut().map_or(Ok(()), |s| s.restart(&link)),
                Some(Command::Send { control, bytes }) => {
                    if let Some(session) = active.as_mut().filter(|s| s.authenticated) {
                        if let Err(error) = session.send(control, &bytes) {
                            if control { sink.event(7, json!({"message":error.to_string()}).to_string().as_bytes()); }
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
                        secret.open::<Signal>(&context, &ciphertext).map_or(Ok(()), |signal| session.signal(signal, port, &link))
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
            packet = socket.recv_from(&mut packets), if active.is_some() => match packet {
                Ok((len, mut source)) => {
                    if let IpAddr::V6(ip) = source.ip() {
                        if let Some(v4) = ip.to_ipv4_mapped() { source = SocketAddr::new(v4.into(), source.port()); }
                    }
                    active.as_mut().unwrap().receive(source, &packets[..len], &link)
                }
                Err(_) => Ok(()),
            },
            _ = timer.tick(), if active.is_some() => active.as_mut().unwrap().tick(&socket, &link).await,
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
