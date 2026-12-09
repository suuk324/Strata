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
pub const LONG_PUNCH_WINDOW: Duration = Duration::from_millis(4500);
pub const CONE_WAVE_2: Duration = Duration::from_millis(240);
pub const SYMMETRIC_WAVES: [Duration; 2] = [Duration::from_millis(30), Duration::from_millis(280)];
pub const SYMMETRIC_SOCKET_COUNT: usize = 128;
const LONG_DIRECT_OFFSETS_MS: [u64; 9] = [0, 70, 180, 400, 750, 1200, 1800, 2600, 3500];
const LONG_EXTRA_WAVES_MS: [u64; 3] = [1100, 2000, 3000];
const SYMMETRIC_NEIGHBOR_RADIUS: u16 = 8;
const SYMMETRIC_NEIGHBOR_WAVES_MS: [u64; 5] = [40, 280, 900, 1800, 3000];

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
    let now = tokio::time::Instant::now();
    let deadline = now + timeout;
    let retry_at = now + timeout / 2;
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
        pending.insert(transaction, (server, request, start));
    }

    let mut retried = false;
    let mut samples = Vec::new();
    let mut buffer = [0u8; 1500];
    while !pending.is_empty() {
        let step_deadline = if !retried {
            retry_at.min(deadline)
        } else {
            deadline
        };
        match tokio::time::timeout_at(step_deadline, socket.recv_from(&mut buffer)).await {
            Ok(Ok((length, source))) => {
                let Some(transaction) = buffer
                    .get(8..length.min(20))
                    .and_then(|id| <[u8; 12]>::try_from(id).ok())
                else {
                    continue;
                };
                let Some(&(server, _, start)) = pending.get(&transaction) else {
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
            Ok(Err(_)) => break,
            Err(_) => {
                if !retried && tokio::time::Instant::now() < deadline {
                    retried = true;
                    for &(server, request, _) in pending.values() {
                        let send = async {
                            match router {
                                Some(udp) => udp.send_routed(&request, server, true).await,
                                None => socket.send_to(&request, server).await,
                            }
                        };
                        let _ = tokio::time::timeout_at(deadline, send).await;
                    }
                    continue;
                }
                break;
            }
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

fn symmetric_neighbor_ports(port: u16) -> Vec<u16> {
    let mut ports = Vec::with_capacity(usize::from(SYMMETRIC_NEIGHBOR_RADIUS) * 2);
    for delta in 1..=SYMMETRIC_NEIGHBOR_RADIUS {
        if let Some(up) = port.checked_add(delta) {
            ports.push(up);
        }
        if let Some(down) = port.checked_sub(delta).filter(|&p| p > 0) {
            ports.push(down);
        }
    }
    ports
}

struct PunchAttempt<'a> {
    coordinator: &'a PunchCoordinator,
    socket: PunchSocket,
    start: Clock,
    window: Duration,
    direct: &'a [(SocketAddr, DirectKind)],
    symmetric_neighbors: &'a [SocketAddr],
    srflx: Option<SocketAddr>,
    deadline: Clock,
    extra_wave: Option<(Duration, Duration)>,
    grid: &'a [(Duration, Vec<u16>)],
}

impl PunchAttempt<'_> {
    fn accept_symmetric_neighbor(&self, peer: SocketAddr) -> bool {
        self.coordinator.local_mapping == Mapping::Symmetric
            && self.coordinator.peer_mapping == Mapping::Symmetric
            && self.srflx.is_some_and(|addr| {
                addr.ip() == peer.ip()
                    && peer.port() > 0
                    && addr.port().abs_diff(peer.port()) <= SYMMETRIC_NEIGHBOR_RADIUS
            })
    }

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
        let t0_cutoff = if self.window > T1_WINDOW {
            self.deadline
        } else {
            start + T0_WINDOW.min(self.window)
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
            let offsets: &[u64] = if self.window > T1_WINDOW {
                &LONG_DIRECT_OFFSETS_MS
            } else {
                &[0, 70, 180]
            };
            for &offset in offsets {
                let at = Duration::from_millis(offset);
                if at >= self.window {
                    break;
                }
                sleep_until(start + at).await;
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
        let symmetric_neighbor_sent = async {
            if is_temporary || self.symmetric_neighbors.is_empty() {
                return;
            }
            let syn = auth.encode(SYN, 0, direct_nonce, [0; 8]);
            let offsets: &[u64] = if self.window > T1_WINDOW {
                &SYMMETRIC_NEIGHBOR_WAVES_MS
            } else {
                &[40, 280]
            };
            for &offset in offsets {
                let at = Duration::from_millis(offset);
                if at >= self.window {
                    break;
                }
                sleep_until(start + at).await;
                for &peer in self.symmetric_neighbors {
                    let _ = self.socket.send(&syn, peer, DirectKind::Birthday).await;
                }
            }
        };
        let waves = async {
            if let Some(peer) = self.srflx {
                if is_temporary {
                    let syn = auth.encode(SYN, 1, cross_nonce, [0; 8]);
                    let mut wave_offsets: Vec<Duration> = SYMMETRIC_WAVES.into_iter().collect();
                    if let Some((_, at)) = self.extra_wave {
                        wave_offsets.push(at);
                    }
                    if self.window > T1_WINDOW {
                        for ms in LONG_EXTRA_WAVES_MS {
                            let at = Duration::from_millis(ms);
                            if at < self.window {
                                wave_offsets.push(at);
                            }
                        }
                    }
                    wave_offsets.sort();
                    wave_offsets.dedup();
                    for wave in wave_offsets {
                        if wave >= self.window {
                            break;
                        }
                        sleep_until((start + wave).max(fallback)).await;
                        let _ = self.socket.send(&syn, peer, DirectKind::Birthday).await;
                    }
                } else if can_grid {
                    let syn = auth.encode(SYN, 1, cross_nonce, [0; 8]);
                    for (at, ports) in self.grid {
                        sleep_until((start + *at).max(fallback)).await;
                        for (sent_idx, &port) in ports.iter().enumerate() {
                            if *at >= Duration::from_millis(1000)
                                && sent_idx > 0
                                && sent_idx % 128 == 0
                            {
                                tokio::time::sleep(Duration::from_millis(1)).await;
                            }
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
                    0 if !is_temporary && Clock::now() <= t0_cutoff => {
                        let kind = if let Some((_, kind)) =
                            self.direct.iter().find(|(addr, _)| *addr == peer)
                        {
                            *kind
                        } else if self.accept_symmetric_neighbor(peer) {
                            DirectKind::Birthday
                        } else {
                            continue;
                        };
                        (coordinator.controller, direct_nonce, kind)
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
            tokio::join!(direct_sent, symmetric_neighbor_sent, waves);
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
        self.run_with_window(candidates, T1_WINDOW).await
    }

    /// Punch with a caller-specified window. When `window > T1_WINDOW`, Epoch-0
    /// acceptance and direct/birthday wave schedules span the extended window.
    pub async fn run_with_window(
        &self,
        candidates: &Candidates,
        window: Duration,
    ) -> Option<DirectPath> {
        self.run_with_sockets_window(
            candidates,
            None,
            window,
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
        bind: impl FnMut() -> io::Result<Arc<UdpSocket>>,
        rng: impl rand::Rng,
    ) -> Option<DirectPath> {
        self.run_with_sockets_window(candidates, extra_wave, T1_WINDOW, bind, rng)
            .await
    }

    /// Custom socket factory with configurable punch window.
    pub async fn run_with_sockets_window(
        &self,
        candidates: &Candidates,
        extra_wave: Option<(Duration, Duration)>,
        window: Duration,
        mut bind: impl FnMut() -> io::Result<Arc<UdpSocket>>,
        mut rng: impl rand::Rng,
    ) -> Option<DirectPath> {
        let window = window.max(Duration::from_millis(1));
        let extra_wave = extra_wave.filter(|&(cone, symmetric)| {
            cone > SYMMETRIC_WAVES[1] && symmetric >= cone && symmetric < window
        });
        let mut direct = Vec::new();
        for (list, kind) in [
            (&candidates.usb_v4, DirectKind::Usb),
            (&candidates.lan_v4, DirectKind::Lan),
            (&candidates.upnp_v4, DirectKind::Upnp),
            (&candidates.srflx_v4, DirectKind::Reflexive),
        ] {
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
        let symmetric_neighbors = if self.local_mapping == Mapping::Symmetric
            && self.peer_mapping == Mapping::Symmetric
        {
            srflx
                .map(|peer| {
                    symmetric_neighbor_ports(peer.port())
                        .into_iter()
                        .map(|port| SocketAddr::new(peer.ip(), port))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut grid = Vec::new();
        if srflx.is_some()
            && self.local_mapping == Mapping::Cone
            && (self.peer_mapping == Mapping::Symmetric || !self.controller)
        {
            let [first, second] = build_cone_port_waves(&mut rng);
            grid.push((Duration::ZERO, first.clone()));
            grid.push((CONE_WAVE_2, second.clone()));
            if let Some((at, _)) = extra_wave {
                use rand::seq::IteratorRandom;
                let occupied: std::collections::HashSet<_> =
                    first.iter().chain(&second).copied().collect();
                let ports = (1024..=u16::MAX)
                    .filter(|port| !occupied.contains(port))
                    .choose_multiple(&mut rng, 512);
                grid.push((at, ports));
            }
            if window > T1_WINDOW {
                use rand::seq::IteratorRandom;
                let occupied: std::collections::HashSet<_> =
                    first.iter().chain(&second).copied().collect();
                let third_random = (1024..=u16::MAX)
                    .filter(|port| !occupied.contains(port))
                    .choose_multiple(&mut rng, 256);
                for (idx, ms) in LONG_EXTRA_WAVES_MS.into_iter().enumerate() {
                    let at = Duration::from_millis(ms);
                    if at < window {
                        let ports = match idx {
                            0 => first.clone(),
                            1 => second.clone(),
                            _ => third_random.clone(),
                        };
                        grid.push((at, ports));
                    }
                }
            }
            grid.sort_by_key(|(at, _)| *at);
        }
        let start = Clock::now();
        let deadline = start + window;
        let persistent = PunchAttempt {
            coordinator: self,
            socket: PunchSocket::Persistent(self.udp.clone()),
            start,
            window,
            direct: &direct,
            symmetric_neighbors: &symmetric_neighbors,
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
                        window,
                        direct: &[],
                        symmetric_neighbors: &[],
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

/// The primary socket determines the advertised mapping; when Symmetric is detected,
/// two extra sockets probe the same endpoint in allocation order within a 250ms budget.
pub async fn probe_nat(udp: &DualUdp, servers: &[SocketAddr], timeout: Duration) -> NatProbe {
    let primary = udp.socket(false);
    let samples = probe_stun_via(&primary, servers, timeout, Some(udp)).await;
    let preliminary = classify_mapping(&samples, None);
    let stride = if preliminary.is_some_and(|profile| profile.mapping == Mapping::Symmetric) {
        let stride_budget = timeout.min(Duration::from_millis(250));
        let stride_deadline = tokio::time::Instant::now() + stride_budget;
        async {
            let best = samples.iter().min_by_key(|sample| sample.rtt)?;
            let one = udp.bind_wan_v4().ok()?;
            let two = udp.bind_wan_v4().ok()?;
            let first = probe_stun(
                &one,
                &[best.server],
                stride_deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await;
            let second = probe_stun(
                &two,
                &[best.server],
                stride_deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await;
            infer_port_stride(&[best.mapped, first.first()?.mapped, second.first()?.mapped])
        }
        .await
    } else {
        None
    };
    NatProbe {
        profile: preliminary.map(|mut profile| {
            profile.port_stride = stride.filter(|&s| s != 0);
            profile
        }),
        samples,
    }
}

pub async fn probe_default_nat(udp: &DualUdp, timeout: Duration) -> NatProbe {
    let servers: Vec<_> =
        futures_util::future::join_all(DEFAULT_STUN_SERVERS.iter().map(|name| async move {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v5::udp::NetworkInventory;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn build_mock_stun_success(tx_id: &[u8], mapped_ip: Ipv4Addr, mapped_port: u16) -> Vec<u8> {
        let mut resp = vec![0x01, 0x01, 0, 12];
        resp.extend_from_slice(&0x2112_A442u32.to_be_bytes());
        resp.extend_from_slice(tx_id);
        let mut attr = Vec::new();
        attr.extend_from_slice(&0x0001u16.to_be_bytes()); // MAPPED-ADDRESS
        attr.extend_from_slice(&8u16.to_be_bytes());
        attr.extend_from_slice(&[0, 1]);
        attr.extend_from_slice(&mapped_port.to_be_bytes());
        attr.extend_from_slice(&mapped_ip.octets());
        resp.extend_from_slice(&attr);
        resp
    }

    #[tokio::test]
    async fn long_window_completes_epoch0_handshake_after_t0_window() {
        let host_udp = Arc::new(DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap());
        let ctrl_udp = Arc::new(DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap());
        let host_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), host_udp.local_port().unwrap());
        let ctrl_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), ctrl_udp.local_port().unwrap());
        let SocketAddr::V4(host_v4) = host_addr else { unreachable!() };
        let SocketAddr::V4(ctrl_v4) = ctrl_addr else { unreachable!() };

        let auth = PunchAuthenticator::new([9; 32], [4; 16]);
        let host = PunchCoordinator {
            udp: host_udp,
            auth: auth.clone(),
            controller: false,
            local_mapping: Mapping::Cone,
            peer_mapping: Mapping::Symmetric,
        };
        let ctrl = PunchCoordinator {
            udp: ctrl_udp,
            auth,
            controller: true,
            local_mapping: Mapping::Symmetric,
            peer_mapping: Mapping::Cone,
        };
        let host_sees = Candidates {
            srflx_v4: vec![ctrl_v4],
            ..Default::default()
        };
        let ctrl_sees = Candidates {
            srflx_v4: vec![host_v4],
            ..Default::default()
        };

        let host_task = tokio::spawn(async move {
            host.run_with_window(&host_sees, LONG_PUNCH_WINDOW).await
        });
        // Delay client start past T0_WINDOW (450ms) to simulate slow SessionAnswer over MQTT.
        tokio::time::sleep(Duration::from_millis(620)).await;
        let ctrl_path = ctrl
            .run_with_window(&ctrl_sees, LONG_PUNCH_WINDOW)
            .await
            .expect("client must punch after 450ms via long window");
        let host_path = host_task
            .await
            .unwrap()
            .expect("host must accept Epoch-0 SYN after 450ms via long window");
        assert_eq!(ctrl_path.kind, DirectKind::Reflexive);
        assert_eq!(host_path.kind, DirectKind::Reflexive);
        ctrl_path.send(b"ping-after-450ms").await.unwrap();
        let mut buf = [0u8; 64];
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let n = host_path.recv(&mut buf).await.unwrap();
                if !is_punch_control(&buf[..n]) {
                    assert_eq!(&buf[..n], b"ping-after-450ms");
                    break;
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn symmetric_x_symmetric_probes_srflx_and_neighbors_never_silent() {
        let host_udp = Arc::new(DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap());
        let ctrl_udp = Arc::new(DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap());
        let host_port = host_udp.local_port().unwrap();
        let ctrl_port = ctrl_udp.local_port().unwrap();

        let host_probe_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let probe_port = host_probe_rx.local_addr().unwrap().port();

        let auth = PunchAuthenticator::new([3; 32], [5; 16]);
        let sym_only_probe = PunchCoordinator {
            udp: ctrl_udp.clone(),
            auth: auth.clone(),
            controller: true,
            local_mapping: Mapping::Symmetric,
            peer_mapping: Mapping::Symmetric,
        };
        let rx_task = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let deadline = Clock::now() + Duration::from_millis(250);
            while let Ok(Ok((len, from))) =
                tokio::time::timeout_at(deadline, host_probe_rx.recv_from(&mut buf)).await
            {
                if is_punch_control(&buf[..len]) {
                    return Some(from);
                }
            }
            None
        });
        let probe_cands = Candidates {
            srflx_v4: vec![std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, probe_port)],
            ..Default::default()
        };
        let neighbor_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let nport = neighbor_rx.local_addr().unwrap().port();
        let neighbor_target_port = nport.saturating_sub(1);
        let neighbor_rx_task = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let deadline = Clock::now() + Duration::from_millis(300);
            while let Ok(Ok((len, _))) =
                tokio::time::timeout_at(deadline, neighbor_rx.recv_from(&mut buf)).await
            {
                if is_punch_control(&buf[..len]) {
                    return true;
                }
            }
            false
        });
        let _ = sym_only_probe
            .run_with_window(&probe_cands, Duration::from_millis(200))
            .await;
        assert!(
            rx_task.await.unwrap().is_some(),
            "SymmetricxSymmetric must probe srflx_v4 directly"
        );
        let neighbor_cands = Candidates {
            srflx_v4: vec![std::net::SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                neighbor_target_port,
            )],
            ..Default::default()
        };
        let _ = sym_only_probe
            .run_with_window(&neighbor_cands, Duration::from_millis(200))
            .await;
        assert!(
            neighbor_rx_task.await.unwrap(),
            "SymmetricxSymmetric must probe srflx.port() +- 8 neighbor window"
        );

        // Advertise srflx ports offset by -1 / -2 from the real socket ports so only the
        // +-8 symmetric neighbor probes can hit the real sockets and complete handshake.
        let host_adv = std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, host_port.saturating_sub(1));
        let ctrl_adv = std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, ctrl_port.saturating_sub(2));
        let host = PunchCoordinator {
            udp: host_udp,
            auth: auth.clone(),
            controller: false,
            local_mapping: Mapping::Symmetric,
            peer_mapping: Mapping::Symmetric,
        };
        let ctrl = PunchCoordinator {
            udp: ctrl_udp,
            auth,
            controller: true,
            local_mapping: Mapping::Symmetric,
            peer_mapping: Mapping::Symmetric,
        };
        let host_cands = Candidates {
            srflx_v4: vec![ctrl_adv],
            ..Default::default()
        };
        let ctrl_cands = Candidates {
            srflx_v4: vec![host_adv],
            ..Default::default()
        };
        let (h_res, c_res) = tokio::join!(
            host.run_with_window(&host_cands, Duration::from_millis(800)),
            ctrl.run_with_window(&ctrl_cands, Duration::from_millis(800)),
        );
        let h_path = h_res.expect("host SymmetricxSymmetric neighbor handshake failed");
        let c_path = c_res.expect("ctrl SymmetricxSymmetric neighbor handshake failed");
        assert_eq!(h_path.kind, DirectKind::Birthday);
        assert_eq!(c_path.kind, DirectKind::Birthday);
    }

    #[tokio::test]
    async fn cone_probe_skips_port_stride_probes() {
        let udp = DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap();
        let req_count = Arc::new(AtomicUsize::new(0));
        let mut servers = Vec::new();
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..3 {
            let srv = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            servers.push(srv.local_addr().unwrap());
            let counter = req_count.clone();
            tasks.spawn(async move {
                let mut buf = [0u8; 128];
                while let Ok((len, from)) = srv.recv_from(&mut buf).await {
                    if len == 20 {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let resp =
                            build_mock_stun_success(&buf[8..20], Ipv4Addr::new(198, 51, 100, 2), 41000);
                        let _ = srv.send_to(&resp, from).await;
                    }
                }
            });
        }
        let measured = probe_nat(&udp, &servers, Duration::from_millis(500)).await;
        tasks.abort_all();
        assert_eq!(
            measured.profile,
            Some(NatProfile {
                mapping: Mapping::Cone,
                port_stride: None,
            })
        );
        assert_eq!(measured.samples.len(), 3);
        assert_eq!(
            req_count.load(Ordering::Relaxed),
            3,
            "Cone mapping must skip the 2 extra port_stride STUN probes"
        );
    }

    #[tokio::test]
    async fn stun_probe_retries_once_at_half_timeout_on_packet_loss() {
        let udp = DualUdp::bind_with_inventory(0, NetworkInventory::default()).unwrap();
        let srv1 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let srv2 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let servers = vec![srv1.local_addr().unwrap(), srv2.local_addr().unwrap()];
        let srv2_hits = Arc::new(AtomicUsize::new(0));
        let srv2_hits_clone = srv2_hits.clone();

        let t1 = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            while let Ok((len, from)) = srv1.recv_from(&mut buf).await {
                if len == 20 {
                    let resp =
                        build_mock_stun_success(&buf[8..20], Ipv4Addr::new(198, 51, 100, 9), 42000);
                    let _ = srv1.send_to(&resp, from).await;
                }
            }
        });
        let t2 = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            while let Ok((len, from)) = srv2.recv_from(&mut buf).await {
                if len == 20 {
                    let hit = srv2_hits_clone.fetch_add(1, Ordering::Relaxed) + 1;
                    if hit == 1 {
                        // Drop first STUN packet to verify timeout/2 retransmit recovers it.
                        continue;
                    }
                    let resp =
                        build_mock_stun_success(&buf[8..20], Ipv4Addr::new(198, 51, 100, 9), 42000);
                    let _ = srv2.send_to(&resp, from).await;
                }
            }
        });

        let measured = probe_nat(&udp, &servers, Duration::from_millis(300)).await;
        t1.abort();
        t2.abort();
        assert_eq!(srv2_hits.load(Ordering::Relaxed), 2);
        assert_eq!(measured.samples.len(), 2);
        assert_eq!(
            measured.profile,
            Some(NatProfile {
                mapping: Mapping::Cone,
                port_stride: None,
            })
        );
    }
}
