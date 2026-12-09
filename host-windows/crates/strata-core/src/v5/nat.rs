use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use lumadesk_proto::stun::{build_stun_binding_request, parse_stun_binding_response};
use tokio::net::UdpSocket;

use super::signal::{Mapping, NatProfile};

pub const DEFAULT_STUN_SERVERS: [&str; 5] = [
    "stun.douyucdn.cn:18000",
    "stun.hitv.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.miwifi.com:3478",
    "stun.l.google.com:19302",
];

pub const T0_WINDOW: Duration = Duration::from_millis(450);
pub const T1_WINDOW: Duration = Duration::from_millis(800);
pub const CONE_WAVE_2: Duration = Duration::from_millis(240);
pub const SYMMETRIC_WAVES: [Duration; 2] = [Duration::from_millis(30), Duration::from_millis(280)];
pub const SYMMETRIC_SOCKET_COUNT: usize = 128;

#[derive(Debug)]
pub struct StunSample {
    pub server: SocketAddr,
    pub mapped: SocketAddr,
    pub rtt: Duration,
}

/// Uses one dedicated, unconnected socket so samples describe the same local endpoint.
pub async fn probe_stun(
    socket: &UdpSocket,
    servers: &[SocketAddr],
    timeout: Duration,
) -> Vec<StunSample> {
    probe_stun_via(socket, servers, timeout, None).await
}

pub(crate) async fn probe_stun_via(
    socket: &UdpSocket,
    servers: &[SocketAddr],
    timeout: Duration,
    router: Option<&DualUdp>,
) -> Vec<StunSample> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut pending = HashMap::new();
    for &server in servers {
        let (request, transaction) = build_stun_binding_request();
        let start = Instant::now();
        let send = async {
            match router {
                Some(udp) => udp.send_routed(&request, server, true).await,
                None => socket.send_to(&request, server).await,
            }
        };
        if !matches!(tokio::time::timeout_at(deadline, send).await, Ok(Ok(_))) {
            continue;
        }
        pending.insert(transaction, (server, start));
    }

    let mut samples = Vec::new();
    let mut buffer = [0u8; 1500];
    while !pending.is_empty() {
        let Ok(Ok((length, source))) =
            tokio::time::timeout_at(deadline, socket.recv_from(&mut buffer)).await
        else {
            break;
        };
        let Some(transaction) = buffer
            .get(8..length.min(20))
            .and_then(|id| <[u8; 12]>::try_from(id).ok())
        else {
            continue;
        };
        let Some(&(server, start)) = pending.get(&transaction) else {
            continue;
        };
        if source != server {
            continue;
        }
        if let Ok(mapped) = parse_stun_binding_response(&buffer[..length], Some(&transaction)) {
            pending.remove(&transaction);
            samples.push(StunSample {
                server,
                mapped,
                rtt: start.elapsed(),
            });
        }
    }
    samples
}

pub fn classify_mapping(samples: &[StunSample], port_stride: Option<i32>) -> Option<NatProfile> {
    let first = samples.first()?;
    if !samples.iter().any(|sample| sample.server != first.server) {
        return None;
    }
    let same_mapping = samples.iter().all(|sample| sample.mapped == first.mapped);
    Some(NatProfile {
        mapping: if same_mapping {
            Mapping::Cone
        } else {
            Mapping::Symmetric
        },
        port_stride: port_stride.filter(|&stride| stride != 0),
    })
}

/// Endpoint-local allocation stride requires ordered samples to a single target.
pub fn infer_port_stride(samples: &[SocketAddr]) -> Option<i32> {
    let [first, second, rest @ ..] = samples else {
        return None;
    };
    let stride = i32::from(second.port()) - i32::from(first.port());
    if stride == 0 || first.ip() != second.ip() {
        return None;
    }
    let mut previous = second;
    for sample in rest {
        if sample.ip() != first.ip()
            || i32::from(sample.port()) - i32::from(previous.port()) != stride
        {
            return None;
        }
        previous = sample;
    }
    Some(stride)
}

/// Grid waves cover the measured non-privileged port allocation range.
pub fn cone_port_waves() -> [Vec<u16>; 2] {
    build_cone_port_waves(&mut rand::rngs::OsRng)
}

fn build_cone_port_waves(rng: &mut impl rand::Rng) -> [Vec<u16>; 2] {
    use rand::seq::IteratorRandom;

    let first: Vec<u16> = (0..512).map(|slot| 1024 + slot * 126).collect();
    let mut second: Vec<u16> = first.iter().step_by(2).map(|port| port + 63).collect();
    let occupied: std::collections::HashSet<_> = first.iter().chain(&second).copied().collect();
    second.extend(
        (1024..=u16::MAX)
            .filter(|port| !occupied.contains(port))
            .choose_multiple(rng, 256),
    );
    [first, second]
}
use super::{signal::Candidates, udp::DualUdp};
use futures_util::{stream::FuturesUnordered, StreamExt};
use hmac::{Hmac, Mac};
use lumadesk_proto::crypto::random_bytes;
use sha2::Sha256;
use std::{io, sync::Arc};
use tokio::time::{sleep_until, timeout_at, Instant as Clock};
use zeroize::Zeroizing;

const T0_FALLBACK: Duration = Duration::from_millis(120);
const WIRE_SIZE: usize = 45;
const SYN: u8 = 1;
const ACK: u8 = 2;
const ACK2: u8 = 3;

pub(crate) fn is_punch_control(bytes: &[u8]) -> bool {
    bytes.len() == WIRE_SIZE && bytes.starts_with(b"S5P")
}

#[derive(Clone)]
pub struct PunchAuthenticator {
    key: Zeroizing<[u8; 32]>,
    token: [u8; 16],
}

impl PunchAuthenticator {
    pub fn new(key: [u8; 32], token: [u8; 16]) -> Self {
        Self {
            key: Zeroizing::new(key),
            token,
        }
    }

    fn mac(&self) -> Hmac<Sha256> {
        Hmac::<Sha256>::new_from_slice(self.key.as_ref()).expect("32-byte HMAC key")
    }

    fn encode(&self, phase: u8, epoch: u8, first: [u8; 8], second: [u8; 8]) -> [u8; WIRE_SIZE] {
        let mut wire = [0; WIRE_SIZE];
        wire[..3].copy_from_slice(b"S5P");
        wire[3] = phase;
        wire[4] = epoch;
        wire[5..21].copy_from_slice(&self.token);
        wire[21..29].copy_from_slice(&first);
        wire[29..37].copy_from_slice(&second);
        let mut mac = self.mac();
        mac.update(&wire[..37]);
        wire[37..].copy_from_slice(&mac.finalize().into_bytes()[..8]);
        wire
    }

    fn decode(&self, wire: &[u8]) -> Option<(u8, u8, [u8; 8], [u8; 8])> {
        if !is_punch_control(wire) || wire[5..21] != self.token {
            return None;
        }
        let mut mac = self.mac();
        mac.update(&wire[..37]);
        mac.verify_truncated_left(&wire[37..]).ok()?;
        Some((
            wire[3],
            wire[4],
            wire[21..29].try_into().ok()?,
            wire[29..37].try_into().ok()?,
        ))
    }

    fn cookie(&self, secret: &[u8; 16], peer: SocketAddr, nonce: [u8; 8]) -> [u8; 8] {
        let mut mac = self.mac();
        mac.update(b"strata-v5-punch-cookie");
        mac.update(secret);
        mac.update(peer.to_string().as_bytes());
        mac.update(&nonce);
        mac.finalize().into_bytes()[..8]
            .try_into()
            .expect("cookie length")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectKind {
    Lan,
    Usb,
    Mesh,
    Ipv6,
    Upnp,
    Reflexive,
    Birthday,
}

impl DirectKind {
    fn physical(self) -> bool {
        matches!(
            self,
            Self::Ipv6 | Self::Upnp | Self::Reflexive | Self::Birthday
        )
    }
}

#[derive(Clone)]
enum PunchSocket {
    Persistent(Arc<DualUdp>),
    Temporary(Arc<UdpSocket>),
}

impl PunchSocket {
    async fn send(&self, bytes: &[u8], peer: SocketAddr, kind: DirectKind) -> io::Result<usize> {
        match self {
            Self::Persistent(udp) => udp.send_routed(bytes, peer, kind.physical()).await,
            Self::Temporary(socket) => socket.send_to(bytes, peer).await,
        }
    }

    async fn recv(&self, bytes: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        match self {
            Self::Persistent(udp) => udp.recv_from(bytes).await,
            Self::Temporary(socket) => socket.recv_from(bytes).await,
        }
    }
}

#[derive(Clone)]
pub struct DirectPath {
    socket: PunchSocket,
    pub remote_addr: SocketAddr,
    pub kind: DirectKind,
    pub setup_time: Duration,
}

impl DirectPath {
    pub fn rebound(udp: Arc<DualUdp>, remote_addr: SocketAddr, kind: DirectKind) -> Self {
        Self {
            socket: PunchSocket::Persistent(udp),
            remote_addr,
            kind,
            setup_time: Duration::ZERO,
        }
    }

    pub async fn recv_from(&self, bytes: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.socket.recv(bytes).await
    }

    pub fn winning_socket(&self) -> Arc<UdpSocket> {
        match &self.socket {
            PunchSocket::Persistent(udp) => udp.socket(self.remote_addr.is_ipv6()),
            PunchSocket::Temporary(socket) => Arc::clone(socket),
        }
    }

    pub async fn send(&self, bytes: &[u8]) -> io::Result<usize> {
        self.socket.send(bytes, self.remote_addr, self.kind).await
    }

    pub async fn recv(&self, bytes: &mut [u8]) -> io::Result<usize> {
        let socket = self.winning_socket();
        loop {
            let (length, peer) = socket.recv_from(bytes).await?;
            if peer == self.remote_addr {
                return Ok(length);
            }
        }
    }
}

pub struct PunchCoordinator {
    pub udp: Arc<DualUdp>,
    pub auth: PunchAuthenticator,
    pub controller: bool,
    pub local_mapping: Mapping,
    pub peer_mapping: Mapping,
}

struct PunchAttempt<'a> {
    coordinator: &'a PunchCoordinator,
    socket: PunchSocket,
    start: Clock,
    direct: &'a [(SocketAddr, DirectKind)],
    srflx: Option<SocketAddr>,
    deadline: Clock,
    extra_wave: Option<(Duration, Duration)>,
    grid: &'a [(Duration, Vec<u16>)],
}

impl PunchAttempt<'_> {
    async fn run(self) -> Option<DirectPath> {
        let start = self.start;
        let coordinator = self.coordinator;
        let known_symmetric = coordinator.local_mapping != coordinator.peer_mapping;
        let is_temporary = matches!(self.socket, PunchSocket::Temporary(_));
        let can_grid = !is_temporary
            && coordinator.local_mapping == Mapping::Cone
            && (known_symmetric || !coordinator.controller)
            && self.srflx.is_some_and(|peer| peer.is_ipv4());
        let fallback = start
            + if known_symmetric {
                Duration::ZERO
            } else {
                T0_FALLBACK
            };
        let direct_nonce = random_bytes();
        let cross_nonce = random_bytes();
        let cookie_secret = random_bytes();
        let auth = &coordinator.auth;
        let direct_sent = async {
            let syn = auth.encode(SYN, 0, direct_nonce, [0; 8]);
            let (local_candidates, wan_candidates): (Vec<_>, Vec<_>) = self
                .direct
                .iter()
                .copied()
                .partition(|&(_, kind)| matches!(kind, DirectKind::Usb | DirectKind::Lan));
            for offset in [0, 70, 180] {
                sleep_until(start + Duration::from_millis(offset)).await;
                if !local_candidates.is_empty() {
                    futures_util::future::join_all(
                        local_candidates
                            .iter()
                            .map(|&(peer, kind)| self.socket.send(&syn, peer, kind)),
                    )
                    .await;
                    if !wan_candidates.is_empty() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
                if !wan_candidates.is_empty() {
                    futures_util::future::join_all(
                        wan_candidates
                            .iter()
                            .map(|&(peer, kind)| self.socket.send(&syn, peer, kind)),
                    )
                    .await;
                }
            }
        };
        let waves = async {
            if let Some(peer) = self.srflx {
                if is_temporary {
                    let syn = auth.encode(SYN, 1, cross_nonce, [0; 8]);
                    for wave in SYMMETRIC_WAVES {
                        sleep_until((start + wave).max(fallback)).await;
                        let _ = self.socket.send(&syn, peer, DirectKind::Birthday).await;
                    }
                    if let Some((_, at)) = self.extra_wave {
                        sleep_until(start + at).await;
                        let _ = self.socket.send(&syn, peer, DirectKind::Birthday).await;
                    }
                } else if can_grid {
                    let syn = auth.encode(SYN, 1, cross_nonce, [0; 8]);
                    for (at, ports) in self.grid {
                        sleep_until((start + *at).max(fallback)).await;
                        for &port in ports {
                            let target = SocketAddr::new(peer.ip(), port);
                            let _ = self.socket.send(&syn, target, DirectKind::Birthday).await;
                        }
                    }
                }
            }
        };
        let listen = async {
            let mut bytes = [0; 256];
            loop {
                let (length, peer) = self.socket.recv(&mut bytes).await.ok()?;
                let Some((phase, epoch, first, second)) = auth.decode(&bytes[..length]) else {
                    continue;
                };
                let (initiator, nonce, kind) = match epoch {
                    0 if !is_temporary && Clock::now() <= start + T0_WINDOW => {
                        let Some((_, kind)) = self.direct.iter().find(|(addr, _)| *addr == peer)
                        else {
                            continue;
                        };
                        (coordinator.controller, direct_nonce, *kind)
                    }
                    1 if (can_grid || is_temporary)
                        && Clock::now() >= fallback
                        && self.srflx.is_some_and(|addr| {
                            addr.ip() == peer.ip() && (!is_temporary || addr == peer)
                        }) =>
                    {
                        (is_temporary, cross_nonce, DirectKind::Birthday)
                    }
                    _ => continue,
                };
                match phase {
                    SYN if !initiator => {
                        let cookie = auth.cookie(&cookie_secret, peer, first);
                        let ack = auth.encode(ACK, epoch, first, cookie);
                        let _ = self.socket.send(&ack, peer, kind).await;
                        continue;
                    }
                    ACK if initiator && first == nonce => {
                        let ack = auth.encode(ACK2, epoch, first, second);
                        if self.socket.send(&ack, peer, kind).await.is_err() {
                            continue;
                        }
                        let _ = self.socket.send(&ack, peer, kind).await;
                    }
                    ACK2 if !initiator && second == auth.cookie(&cookie_secret, peer, first) => {}
                    _ => continue,
                }
                return Some(DirectPath {
                    socket: self.socket.clone(),
                    remote_addr: peer,
                    kind,
                    setup_time: start.elapsed(),
                });
            }
        };
        let sends = async {
            tokio::join!(direct_sent, waves);
            std::future::pending::<()>().await;
        };
        timeout_at(self.deadline, async {
            tokio::select! {
                path = listen => path,
                () = sends => unreachable!("punch sends wait for receive"),
            }
        })
        .await
        .ok()
        .flatten()
    }
}

impl PunchCoordinator {
    /// Call concurrently on both peers after exchanging authenticated candidates.
    /// Socket ownership stays in the race, so dropping the race closes every loser.
    pub async fn run(&self, candidates: &Candidates) -> Option<DirectPath> {
        self.run_with_sockets(
            candidates,
            None,
            || self.udp.bind_wan_v4(),
            rand::rngs::OsRng,
        )
        .await
    }

    /// Validates the same new socket in both directions before publishing an upgrade.
    /// Both peers run this exchange while their relay receive loop is still active.
    pub async fn validate_upgrade(
        &self,
        path: &DirectPath,
        budget: Duration,
        max_jitter: Duration,
    ) -> Option<[Duration; 3]> {
        const EPOCH: u8 = 2;
        const PING: u8 = 4;
        const PONG: u8 = 5;
        const READY: u8 = 6;
        const READY_ACK: u8 = 7;
        let mut role = [0; 8];
        role[0] = u8::from(self.controller);
        let mut remote_role = role;
        remote_role[0] ^= 1;
        let mut samples = [Duration::ZERO; 3];
        let mut sample_count = 0;
        let mut challenges = std::collections::VecDeque::new();
        let ready_nonce = random_bytes();
        let mut ready = false;
        let mut peer_ready = None;
        let mut ready_ack = false;
        let mut retry = tokio::time::interval(SYMMETRIC_WAVES[0]);
        let mut buffer = [0; 1500];
        timeout_at(Clock::now() + budget, async {
            loop {
                tokio::select! {
                    _ = retry.tick() => {
                        if ready {
                            path.send(&self.auth.encode(READY, EPOCH, ready_nonce, role)).await.ok()?;
                        } else {
                            let nonce = random_bytes();
                            if challenges.len() >= 32 {
                                challenges.pop_front();
                            }
                            challenges.push_back((nonce, Clock::now()));
                            path.send(&self.auth.encode(PING, EPOCH, nonce, role)).await.ok()?;
                        }
                    }
                    result = path.recv(&mut buffer) => {
                        let length = result.ok()?;
                        let Some((phase, EPOCH, nonce, source)) = self.auth.decode(&buffer[..length]) else {
                            continue;
                        };
                        if source != remote_role {
                            continue;
                        }
                        match phase {
                            PING => {
                                path.send(&self.auth.encode(PONG, EPOCH, nonce, role)).await.ok()?;
                            }
                            PONG if !ready => {
                                let Some((_, sent_at)) = challenges.iter().find(|(challenge, _)| *challenge == nonce) else {
                                    continue;
                                };
                                samples[sample_count] = sent_at.elapsed();
                                challenges.clear();
                                sample_count += 1;
                                if sample_count == samples.len() {
                                    let low = samples.iter().min()?;
                                    let high = samples.iter().max()?;
                                    if high.saturating_sub(*low) > max_jitter {
                                        return None;
                                    }
                                    ready = true;
                                }
                                retry.reset_immediately();
                            }
                            READY => peer_ready = Some(nonce),
                            READY_ACK if nonce == ready_nonce => ready_ack = true,
                            _ => {}
                        }
                        if let (true, Some(peer_nonce)) = (ready, peer_ready) {
                            let ack = self.auth.encode(READY_ACK, EPOCH, peer_nonce, role);
                            path.send(&ack).await.ok()?;
                            if ready_ack {
                                path.send(&ack).await.ok()?;
                                return Some(samples);
                            }
                        }
                    }
                }
            }
        }).await.ok().flatten()
    }

    /// Custom socket factory for platform network binding and controlled test networks.
    /// An optional extra wave uses (cone offset, symmetric offset) within T1.
    pub async fn run_with_sockets(
        &self,
        candidates: &Candidates,
        extra_wave: Option<(Duration, Duration)>,
        mut bind: impl FnMut() -> io::Result<Arc<UdpSocket>>,
        mut rng: impl rand::Rng,
    ) -> Option<DirectPath> {
        let extra_wave = extra_wave.filter(|&(cone, symmetric)| {
            cone > SYMMETRIC_WAVES[1] && symmetric >= cone && symmetric < T1_WINDOW
        });
        let mut direct = Vec::new();
        for (list, kind) in [
            (&candidates.usb_v4, DirectKind::Usb),
            (&candidates.lan_v4, DirectKind::Lan),
            (&candidates.upnp_v4, DirectKind::Upnp),
            (&candidates.srflx_v4, DirectKind::Reflexive),
        ] {
            if kind == DirectKind::Reflexive && self.peer_mapping != Mapping::Cone {
                continue;
            }
            direct.extend(
                list.iter()
                    .take(16)
                    .copied()
                    .map(|addr| (addr.into(), kind)),
            );
        }
        direct.extend(
            candidates
                .mesh_ips
                .iter()
                .take(16)
                .copied()
                .map(|addr| (addr, DirectKind::Mesh)),
        );
        direct.extend(
            candidates
                .global_v6
                .iter()
                .take(16)
                .copied()
                .map(|addr| (addr.into(), DirectKind::Ipv6)),
        );
        let srflx = candidates.srflx_v4.first().copied().map(SocketAddr::V4);
        let mut grid = Vec::new();
        if srflx.is_some()
            && self.local_mapping == Mapping::Cone
            && (self.peer_mapping == Mapping::Symmetric || !self.controller)
        {
            let [first, second] = build_cone_port_waves(&mut rng);
            if let Some((at, _)) = extra_wave {
                use rand::seq::IteratorRandom;
                let occupied: std::collections::HashSet<_> =
                    first.iter().chain(&second).copied().collect();
                let ports = (1024..=u16::MAX)
                    .filter(|port| !occupied.contains(port))
                    .choose_multiple(&mut rng, 512);
                grid.push((at, ports));
            }
            grid.insert(0, (CONE_WAVE_2, second));
            grid.insert(0, (Duration::ZERO, first));
        }
        let start = Clock::now();
        let deadline = start + T1_WINDOW;
        let persistent = PunchAttempt {
            coordinator: self,
            socket: PunchSocket::Persistent(self.udp.clone()),
            start,
            direct: &direct,
            srflx,
            deadline,
            extra_wave,
            grid: &grid,
        };
        let symmetric = async {
            if self.peer_mapping != Mapping::Cone
                || (self.local_mapping == Mapping::Cone && !self.controller)
                || srflx.is_none()
            {
                return std::future::pending().await;
            }
            if self.local_mapping == Mapping::Cone {
                sleep_until(start + T0_FALLBACK).await;
            }
            let mut attempts = FuturesUnordered::new();
            for _ in 0..SYMMETRIC_SOCKET_COUNT {
                let Ok(socket) = bind() else {
                    continue;
                };
                attempts.push(
                    PunchAttempt {
                        coordinator: self,
                        socket: PunchSocket::Temporary(socket),
                        start,
                        direct: &[],
                        srflx,
                        deadline,
                        extra_wave,
                        grid: &[],
                    }
                    .run(),
                );
            }
            while let Some(result) = attempts.next().await {
                if result.is_some() {
                    return result;
                }
            }
            None
        };
        tokio::pin!(symmetric);
        tokio::select! {
            Some(path) = persistent.run() => Some(path),
            Some(path) = &mut symmetric => Some(path),
            () = sleep_until(deadline) => None,
        }
    }
}

pub struct NatProbe {
    pub samples: Vec<StunSample>,
    pub profile: Option<NatProfile>,
}

/// The primary socket determines the advertised mapping; the two extra sockets
/// probe the same endpoint in allocation order.
pub async fn probe_nat(udp: &DualUdp, servers: &[SocketAddr], timeout: Duration) -> NatProbe {
    let primary = udp.socket(false);
    let samples = probe_stun_via(&primary, servers, timeout, Some(udp)).await;
    let stride = async {
        let best = samples.iter().min_by_key(|sample| sample.rtt)?;
        let one = udp.bind_wan_v4().ok()?;
        let two = udp.bind_wan_v4().ok()?;
        let first = probe_stun(&one, &[best.server], timeout).await;
        let second = probe_stun(&two, &[best.server], timeout).await;
        infer_port_stride(&[best.mapped, first.first()?.mapped, second.first()?.mapped])
    }
    .await;
    NatProbe {
        profile: classify_mapping(&samples, stride),
        samples,
    }
}

pub async fn probe_default_nat(udp: &DualUdp, timeout: Duration) -> NatProbe {
    let servers: Vec<_> =
        futures_util::future::join_all(DEFAULT_STUN_SERVERS[..3].iter().map(|name| async move {
            tokio::time::timeout(timeout, tokio::net::lookup_host(*name))
                .await
                .ok()?
                .ok()?
                .find(SocketAddr::is_ipv4)
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
    probe_nat(udp, &servers, timeout).await
}
