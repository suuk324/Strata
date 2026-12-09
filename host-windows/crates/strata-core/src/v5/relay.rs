use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use lumadesk_proto::{media::UdpChannel, turn::*};
use rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf},
    net::{lookup_host, TcpStream, UdpSocket},
    sync::{mpsc, watch},
    time::{interval_at, sleep_until, timeout, timeout_at, Instant},
};
use tokio_rustls::TlsConnector;

use super::{
    nat::{is_punch_control, DirectKind, DirectPath, PunchCoordinator},
    session::{Received, Route, Session},
    signal::Candidates,
    udp::bind_physical_udp,
};

pub const DIRECT_PROTECTION: Duration = Duration::from_millis(900);
pub const UPGRADE_INTERVAL: Duration = Duration::from_secs(15);
pub const RELAY_QUEUE: usize = 1024;
const CHANNEL: u16 = 0x4000;
const LIFETIME: u32 = 600;
const PROBE_COUNT: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnProtocol {
    Udp,
    Tcp,
    Tls,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TurnNode {
    pub host: String,
    pub username: String,
    pub password: String,
    pub udp_port: u16,
    pub tcp_port: u16,
    pub tls_port: u16,
}

impl TurnNode {
    pub fn standard(host: String, username: String, password: String) -> Self {
        Self {
            host,
            username,
            password,
            udp_port: 3478,
            tcp_port: 3478,
            tls_port: 443,
        }
    }

    pub fn valid(&self) -> bool {
        !self.host.trim().is_empty() && !self.username.is_empty() && !self.password.is_empty()
    }

    fn port(&self, protocol: TurnProtocol) -> u16 {
        match protocol {
            TurnProtocol::Udp => self.udp_port,
            TurnProtocol::Tcp => self.tcp_port,
            TurnProtocol::Tls => self.tls_port,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TurnMeasurement {
    pub protocol: TurnProtocol,
    pub rtt: Duration,
    pub sent: usize,
    pub received: usize,
}

impl TurnMeasurement {
    pub fn loss_pct(self) -> f64 {
        100.0 * self.sent.saturating_sub(self.received) as f64 / self.sent as f64
    }
}

trait AsyncTransport: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncTransport for T {}
type Stream = Box<dyn AsyncTransport>;

enum WireRx {
    Datagram(Arc<UdpSocket>),
    Stream {
        io: ReadHalf<Stream>,
        buffered: Vec<u8>,
    },
}

enum WireTx {
    Datagram(Arc<UdpSocket>),
    Stream(WriteHalf<Stream>),
}

struct Wire {
    rx: WireRx,
    tx: WireTx,
}

impl WireRx {
    async fn receive(&mut self) -> Result<Vec<u8>> {
        match self {
            Self::Datagram(socket) => {
                let mut bytes = vec![0; 65_535];
                let used = socket.recv(&mut bytes).await?;
                bytes.truncate(used);
                Ok(bytes)
            }
            Self::Stream { io, buffered } => loop {
                if let Some((len, consumed)) = turn_tcp_frame_extent(buffered)? {
                    if buffered.len() >= consumed {
                        let frame = buffered[..len].to_vec();
                        buffered.drain(..consumed);
                        return Ok(frame);
                    }
                }
                let mut bytes = [0u8; 4096];
                let count = io.read(&mut bytes).await?;
                ensure!(count != 0, "TURN stream disconnected");
                buffered.extend_from_slice(&bytes[..count]);
            },
        }
    }
}

impl WireTx {
    async fn send(&mut self, frame: &[u8]) -> Result<()> {
        match self {
            Self::Datagram(socket) => {
                socket.send(frame).await?;
            }
            Self::Stream(io) => io.write_all(&encode_turn_tcp_frame(frame)).await?,
        }
        Ok(())
    }
}

impl Wire {
    async fn connect(node: &TurnNode, protocol: TurnProtocol) -> Result<Self> {
        let port = node.port(protocol);
        ensure!(port != 0, "TURN transport disabled");
        if protocol == TurnProtocol::Udp {
            let addr = lookup_host((node.host.as_str(), port))
                .await?
                .min_by_key(SocketAddr::is_ipv6)
                .context("TURN hostname has no addresses")?;
            let local = if addr.is_ipv6() {
                SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
            } else {
                SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
            };
            let socket = bind_physical_udp(local, addr)?;
            socket.connect(addr).await?;
            return Ok(Self {
                rx: WireRx::Datagram(socket.clone()),
                tx: WireTx::Datagram(socket),
            });
        }
        let stream = TcpStream::connect((node.host.as_str(), port)).await?;
        stream.set_nodelay(true)?;
        let stream: Stream = if protocol == TurnProtocol::Tls {
            let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)] // v5 explicitly selects the ring provider.
            let config = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = ServerName::try_from(node.host.clone())?;
            Box::new(
                TlsConnector::from(Arc::new(config))
                    .connect(name, stream)
                    .await?,
            )
        } else {
            Box::new(stream)
        };
        let (rx, tx) = tokio::io::split(stream);
        Ok(Self {
            rx: WireRx::Stream {
                io: rx,
                buffered: Vec::new(),
            },
            tx: WireTx::Stream(tx),
        })
    }

    async fn transact(
        &mut self,
        tx: [u8; 12],
        packet: Vec<u8>,
        key: Option<[u8; 16]>,
        budget: Duration,
    ) -> Result<TurnMessage> {
        let udp = matches!(&self.tx, WireTx::Datagram(_));
        timeout(budget, async {
            self.tx.send(&packet).await?;
            let delay = Duration::from_millis(300);
            let mut retry = interval_at(Instant::now() + delay, delay);
            loop {
                let frame = tokio::select! {
                    frame = self.rx.receive() => frame?,
                    _ = retry.tick(), if udp => {
                        self.tx.send(&packet).await?;
                        continue;
                    }
                };
                if frame.get(8..20) != Some(&tx[..]) {
                    continue;
                }
                let parsed = match key {
                    Some(key) => parse_control(&frame, &key),
                    None => parse_turn_message(&frame),
                };
                if let Some(message) = parsed {
                    return Ok(message);
                }
            }
        })
        .await?
    }
}

fn parse_control(frame: &[u8], key: &[u8; 16]) -> Option<TurnMessage> {
    parse_authenticated_message(frame, key).or_else(|| {
        // Some TURN deployments reject a bind before producing MESSAGE-INTEGRITY.
        // The caller still checks the 96-bit transaction on the connected transport.
        let message = parse_turn_message(frame)?;
        matches!(
            message,
            TurnMessage::ErrorResponse {
                msg_type: MSG_CHANNEL_BIND_ERR,
                code: 400 | 403,
                ..
            } | TurnMessage::ErrorResponse {
                code: 438,
                nonce: Some(_),
                ..
            }
        )
        .then_some(message)
    })
}

struct Credentials {
    user: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
}

#[derive(Clone, Copy)]
enum Maintenance {
    Refresh,
    Permission,
    Bind,
}

impl Maintenance {
    fn request(self, tx: &[u8; 12], peer: SocketAddr, auth: &Credentials) -> Vec<u8> {
        let auth = auth.context();
        match self {
            Self::Refresh => build_refresh_request(tx, LIFETIME, &auth),
            Self::Permission => build_create_permission_request(tx, peer.ip(), &auth),
            Self::Bind => build_channel_bind_request(tx, CHANNEL, peer, &auth),
        }
    }
}

impl Credentials {
    fn context(&self) -> TurnAuthContext<'_> {
        TurnAuthContext {
            username: &self.user,
            realm: &self.realm,
            nonce: &self.nonce,
            ha1_key: &self.key,
        }
    }
}

pub struct RelayAllocation {
    wire: Wire,
    auth: Credentials,
    budget: Duration,
    lifetime_secs: u32,
    pub relayed_addr: SocketAddr,
    pub measurement: TurnMeasurement,
}

impl RelayAllocation {
    async fn allocate(node: &TurnNode, protocol: TurnProtocol, budget: Duration) -> Result<Self> {
        let mut wire = timeout(budget, Wire::connect(node, protocol)).await??;
        let tx = new_tx_id();
        let challenge = wire
            .transact(
                tx,
                build_allocate_request(&tx, LIFETIME, None),
                None,
                budget,
            )
            .await?;
        let TurnMessage::ErrorResponse {
            msg_type: MSG_ALLOCATE_ERR,
            code: 401,
            realm: Some(realm),
            nonce: Some(nonce),
            ..
        } = challenge
        else {
            bail!("TURN did not send a long-term credential challenge");
        };
        let key = compute_turn_ha1(&node.username, &realm, &node.password);
        let mut auth = Credentials {
            user: node.username.clone(),
            realm,
            nonce,
            key,
        };
        let mut response = None;
        for _ in 0..2 {
            let tx = new_tx_id();
            let message = wire
                .transact(
                    tx,
                    build_allocate_request(&tx, LIFETIME, Some(&auth.context())),
                    Some(key),
                    budget,
                )
                .await?;
            match message {
                TurnMessage::ErrorResponse {
                    msg_type: MSG_ALLOCATE_ERR,
                    code: 438,
                    nonce: Some(nonce),
                    ..
                } => auth.nonce = nonce,
                _ => {
                    response = Some(message);
                    break;
                }
            }
        }
        let Some(TurnMessage::AllocateSuccess {
            relayed_addr,
            lifetime_secs,
            ..
        }) = response
        else {
            bail!("TURN allocation rejected");
        };
        ensure!(
            lifetime_secs > 0,
            "TURN returned a zero allocation lifetime"
        );
        let measurement = match measure(&mut wire, &auth, protocol, budget).await {
            Ok(measured) => measured,
            Err(error) => {
                let release = build_refresh_request(&new_tx_id(), 0, &auth.context());
                let _ = timeout(budget, wire.tx.send(&release)).await;
                return Err(error);
            }
        };
        Ok(Self {
            wire,
            auth,
            budget,
            relayed_addr,
            lifetime_secs,
            measurement,
        })
    }

    pub async fn release(mut self) -> Result<()> {
        let tx = new_tx_id();
        let packet = build_refresh_request(&tx, 0, &self.auth.context());
        timeout(self.budget, self.wire.tx.send(&packet)).await?
    }

    async fn attach_request(&mut self, request: Maintenance, peer: SocketAddr) -> Result<TurnMessage> {
        for attempt in 0..2 {
            let id = new_tx_id();
            let packet = request.request(&id, peer, &self.auth);
            match self.wire.transact(id, packet, Some(self.auth.key), self.budget).await? {
                TurnMessage::ErrorResponse { code: 438, nonce: Some(nonce), .. } if attempt == 0 => {
                    self.auth.nonce = nonce;
                }
                response => return Ok(response),
            }
        }
        unreachable!("second TURN maintenance response is returned")
    }

    pub async fn attach(mut self, peer: SocketAddr) -> Result<RelayPath> {
        let response = self.attach_request(Maintenance::Permission, peer).await?;
        ensure!(
            matches!(response, TurnMessage::CreatePermissionSuccess { .. }),
            "TURN permission rejected"
        );
        let bind = self.attach_request(Maintenance::Bind, peer).await;
        let bound = matches!(bind, Ok(TurnMessage::ChannelBindSuccess { .. }));
        let disabled = matches!(
            bind,
            Ok(TurnMessage::ErrorResponse {
                msg_type: MSG_CHANNEL_BIND_ERR,
                code: 400 | 403,
                ..
            })
        );
        let channel_bind_disabled = Arc::new(AtomicBool::new(disabled));
        let (outgoing, from_session) = mpsc::channel(RELAY_QUEUE);
        let (to_session, incoming) = mpsc::channel(RELAY_QUEUE);
        tokio::spawn(self.drive(
            peer,
            from_session,
            to_session,
            bound,
            channel_bind_disabled.clone(),
        ));
        Ok(RelayPath {
            remote_addr: peer,
            outgoing,
            incoming,
            channel_bind_disabled,
        })
    }

    async fn drive(
        self,
        peer: SocketAddr,
        mut from_session: mpsc::Receiver<Vec<u8>>,
        to_session: mpsc::Sender<Vec<u8>>,
        bound: bool,
        disabled: Arc<AtomicBool>,
    ) {
        let Wire { mut rx, tx } = self.wire;
        let (control_tx, mut control_rx) = mpsc::channel::<Vec<u8>>(16);
        let budget = self.budget;
        let writer = tokio::spawn(async move {
            let mut tx = tx;
            let mut auth = self.auth;
            let mut maintenance = interval_at(
                Instant::now()
                    + Duration::from_secs(u64::from(self.lifetime_secs / 2).clamp(1, 150)),
                Duration::from_secs(u64::from(self.lifetime_secs / 2).clamp(1, 150)),
            );
            let mut pending = HashMap::new();
            let udp = matches!(&tx, WireTx::Datagram(_));
            let retry_interval = Duration::from_millis(350);
            let mut retry_packets = HashMap::new();
            let mut retry_tick = interval_at(Instant::now() + retry_interval, retry_interval);
            let mut channel_active = bound;
            loop {
                let frames: Vec<Vec<u8>> = tokio::select! {
                    control = control_rx.recv() => {
                        let Some(control) = control else { break; };
                        let Some(message) = parse_control(&control, &auth.key) else {
                            continue;
                        };
                        match message {
                            TurnMessage::ChannelBindSuccess { tx_id }
                                if matches!(pending.remove(&tx_id), Some((Maintenance::Bind, _))) =>
                            {
                                channel_active = true;
                                continue;
                            }
                            TurnMessage::ErrorResponse { tx_id, msg_type: MSG_CHANNEL_BIND_ERR, code: 400 | 403, .. }
                                if matches!(pending.remove(&tx_id), Some((Maintenance::Bind, _))) =>
                            {
                                disabled.store(true, Ordering::Release);
                                channel_active = false;
                                continue;
                            }
                            TurnMessage::ErrorResponse { tx_id, code: 438, nonce: Some(nonce), .. } => {
                                let Some((request, false)) = pending.remove(&tx_id) else { continue; };
                                auth.nonce = nonce;
                                let retry = new_tx_id();
                                pending.insert(retry, (request, true));
                                let packet = request.request(&retry, peer, &auth);
                                if udp {
                                    retry_packets.insert(retry, (packet.clone(), 3));
                                }
                                vec![packet]
                            }
                            TurnMessage::RefreshSuccess { tx_id, lifetime_secs }
                                if matches!(pending.remove(&tx_id), Some((Maintenance::Refresh, _))) =>
                            {
                                let period = Duration::from_secs(u64::from(lifetime_secs / 2).clamp(1, 150));
                                maintenance = interval_at(Instant::now() + period, period);
                                continue;
                            }
                            TurnMessage::CreatePermissionSuccess { tx_id } => {
                                pending.remove(&tx_id);
                                continue;
                            }
                            _ => continue,
                        }
                    }
                    _ = retry_tick.tick(), if udp => {
                        let mut frames = Vec::new();
                        retry_packets.retain(|id, (packet, left): &mut (Vec<u8>, u8)| {
                            if !pending.contains_key(id) || *left == 0 {
                                return false;
                            }
                            *left -= 1;
                            frames.push(packet.clone());
                            true
                        });
                        frames
                    }
                    _ = maintenance.tick() => {
                        pending.clear();
                        retry_packets.clear();
                        let renew = [Maintenance::Refresh, Maintenance::Permission];
                        let mut frames = Vec::new();
                        for request in renew {
                            let id = new_tx_id();
                            pending.insert(id, (request, false));
                            let packet = request.request(&id, peer, &auth);
                            if udp {
                                retry_packets.insert(id, (packet.clone(), 3));
                            }
                            frames.push(packet);
                        }
                        if !disabled.load(Ordering::Acquire) {
                            let id = new_tx_id();
                            pending.insert(id, (Maintenance::Bind, false));
                            let packet = Maintenance::Bind.request(&id, peer, &auth);
                            if udp {
                                retry_packets.insert(id, (packet.clone(), 3));
                            }
                            frames.push(packet);
                        }
                        frames
                    }
                    payload = from_session.recv() => {
                        let Some(payload) = payload else { break; };
                        if channel_active {
                            vec![wrap_channel_data(CHANNEL, &payload)]
                        } else {
                            vec![build_send_indication(peer, &payload)]
                        }
                    }
                };
                for frame in frames {
                    if !matches!(timeout(budget, tx.send(&frame)).await, Ok(Ok(()))) {
                        return;
                    }
                }
            }
            let release = build_refresh_request(&new_tx_id(), 0, &auth.context());
            let _ = timeout(budget, tx.send(&release)).await;
        });
        tokio::pin!(writer);
        loop {
            tokio::select! {
                _ = &mut writer => break,
                result = rx.receive() => {
                    let Ok(frame) = result else { break; };
                    if let Some((CHANNEL, data)) = parse_channel_data(&frame) {
                        // The server can still send ChannelData until its binding expires.
                        if data.len() <= Route::Relay.mtu() {
                            let _ = to_session.try_send(data.to_vec());
                        }
                    } else if let Some(TurnMessage::DataIndication { peer_addr, data }) = parse_turn_message(&frame) {
                        if peer_addr == peer && data.len() <= Route::Relay.mtu() {
                            let _ = to_session.try_send(data);
                        }
                    } else {
                        let _ = control_tx.try_send(frame);
                    }
                }
            }
        }
        drop(control_tx);
    }
}

async fn measure(
    wire: &mut Wire,
    auth: &Credentials,
    protocol: TurnProtocol,
    budget: Duration,
) -> Result<TurnMeasurement> {
    let mut sent = HashMap::new();
    for _ in 0..PROBE_COUNT {
        let tx = new_tx_id();
        let now = Instant::now();
        timeout(
            budget,
            wire.tx
                .send(&build_refresh_request(&tx, LIFETIME, &auth.context())),
        )
        .await??;
        sent.insert(tx, now);
    }
    let deadline = Instant::now() + budget;
    let mut samples = Vec::new();
    while !sent.is_empty() {
        let Ok(frame) = timeout_at(deadline, wire.rx.receive()).await else {
            break;
        };
        if let Some(TurnMessage::RefreshSuccess { tx_id, .. }) =
            parse_authenticated_message(&frame?, &auth.key)
        {
            if let Some(at) = sent.remove(&tx_id) {
                samples.push(at.elapsed());
            }
        }
    }
    samples.sort_unstable();
    let rtt = *samples
        .get(samples.len() / 2)
        .context("no authenticated TURN RTT sample")?;
    Ok(TurnMeasurement {
        protocol,
        rtt,
        sent: PROBE_COUNT,
        received: samples.len(),
    })
}

pub struct TurnTransportRace {
    pub custom: Option<TurnNode>,
    pub cloudflare: Option<TurnNode>,
    pub transaction_timeout: Duration,
}

pub enum ConnectionPath {
    Direct(DirectPath),
    Relay(RelayAllocation),
}

const PROTOCOLS: [TurnProtocol; 3] = [TurnProtocol::Udp, TurnProtocol::Tcp, TurnProtocol::Tls];

impl TurnTransportRace {
    pub async fn connect(
        &self,
        coordinator: &PunchCoordinator,
        candidates: &Candidates,
    ) -> Result<ConnectionPath> {
        let started = Instant::now();
        tokio::select! {
            biased;
            Some(path) = coordinator.run(candidates) => Ok(ConnectionPath::Direct(path)),
            relay = self.activate(started) => Ok(ConnectionPath::Relay(relay?)),
        }
    }

    async fn node(&self, node: &TurnNode) -> [Result<RelayAllocation>; 3] {
        futures_util::future::join_all(PROTOCOLS.map(|protocol| async move {
            RelayAllocation::allocate(node, protocol, self.transaction_timeout).await
        }))
        .await
        .try_into()
        .unwrap_or_else(|_| unreachable!("three transport probes"))
    }

    /// Run the direct race concurrently. A successful direct race should drop this future.
    pub async fn activate(&self, direct_started: Instant) -> Result<RelayAllocation> {
        sleep_until(direct_started + DIRECT_PROTECTION).await;
        for node in [&self.custom, &self.cloudflare]
            .into_iter()
            .flatten()
            .filter(|node| node.valid())
        {
            let mut usable = Vec::new();
            for allocation in self.node(node).await.into_iter().flatten() {
                if allocation.measurement.loss_pct() < 5.0 {
                    usable.push(allocation);
                } else {
                    let _ = allocation.release().await;
                }
            }
            usable.sort_unstable_by_key(|relay| relay.measurement.rtt);
            if !usable.is_empty() {
                let selected = usable.remove(0);
                for allocation in usable {
                    let _ = allocation.release().await;
                }
                return Ok(selected);
            }
        }
        Err(anyhow!("no usable TURN transport"))
    }

    pub async fn diagnose(&self, node: &TurnNode) -> [(TurnProtocol, Option<TurnMeasurement>); 3] {
        let [udp, tcp, tls] = self.node(node).await;
        let summarize = |result: Result<RelayAllocation>| async move {
            if let Ok(relay) = result {
                let measured = relay.measurement;
                let _ = relay.release().await;
                Some(measured)
            } else {
                None
            }
        };
        let (udp, tcp, tls) = tokio::join!(summarize(udp), summarize(tcp), summarize(tls));
        [
            (TurnProtocol::Udp, udp),
            (TurnProtocol::Tcp, tcp),
            (TurnProtocol::Tls, tls),
        ]
    }
}

pub struct RelayPath {
    pub remote_addr: SocketAddr,
    outgoing: mpsc::Sender<Vec<u8>>,
    incoming: mpsc::Receiver<Vec<u8>>,
    channel_bind_disabled: Arc<AtomicBool>,
}

impl RelayPath {
    pub fn channel_bind_disabled(&self) -> bool {
        self.channel_bind_disabled.load(Ordering::Acquire)
    }

    pub async fn send(&self, payload: Vec<u8>) -> Result<()> {
        ensure!(payload.len() <= Route::Relay.mtu(), "relay MTU exceeded");
        self.outgoing
            .send(payload)
            .await
            .map_err(|_| anyhow!("TURN allocation closed"))
    }

    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.incoming.recv().await
    }
}

pub fn is_usb_socket_addr(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => {
            let o = v4.ip().octets();
            (o[0] == 169 && o[1] == 254)
                || (o[0] == 172 && o[1] == 20 && o[2] == 10)
                || (o[0] == 192 && o[1] == 168 && o[2] == 42)
        }
        SocketAddr::V6(_) => false,
    }
}

pub fn is_lan_socket_addr(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => {
            let ip = v4.ip();
            ip.is_private() || ip.is_link_local() || ip.is_loopback()
        }
        SocketAddr::V6(v6) => {
            let ip = v6.ip();
            (ip.segments()[0] & 0xfe00) == 0xfc00
                || ip.is_unicast_link_local()
                || ip.is_loopback()
        }
    }
}

pub fn is_mesh_socket_addr(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => {
            let o = v4.ip().octets();
            o[0] == 100 && (o[1] & 0xc0) == 64
        }
        SocketAddr::V6(_) => false,
    }
}

pub fn classify_direct_path_kind(kind: DirectKind, remote_addr: SocketAddr) -> &'static str {
    if kind == DirectKind::Usb || is_usb_socket_addr(remote_addr) {
        "usb"
    } else if kind == DirectKind::Mesh || is_mesh_socket_addr(remote_addr) {
        "mesh"
    } else if kind == DirectKind::Lan || is_lan_socket_addr(remote_addr) {
        "lan"
    } else if remote_addr.is_ipv6() || kind == DirectKind::Ipv6 {
        "ipv6_direct"
    } else {
        "p2p"
    }
}

/// Owns the active transport and keeps the old receive path alive until a
/// peer-coordinated drain is complete. Session keys and ARQ state stay above it.
pub struct MigratingRoute {
    relay: Option<RelayPath>,
    direct: Option<DirectPath>,
}

pub enum TransportEvent {
    Session(Received),
    RoundTrip(Duration),
}

impl MigratingRoute {
    pub fn new(relay: RelayPath) -> Self {
        Self {
            relay: Some(relay),
            direct: None,
        }
    }

    pub fn switch(&mut self, path: DirectPath) {
        self.direct = Some(path);
    }

    pub fn direct(path: DirectPath) -> Self {
        Self {
            relay: None,
            direct: Some(path),
        }
    }

    pub fn direct_path(&self) -> Option<&DirectPath> {
        self.direct.as_ref()
    }

    pub fn current_route(&self) -> Route {
        match self.direct.as_ref() {
            Some(path)
                if matches!(
                    classify_direct_path_kind(path.kind, path.remote_addr),
                    "usb" | "lan"
                ) =>
            {
                Route::Lan
            }
            Some(_) => Route::Wan,
            None => Route::Relay,
        }
    }

    /// Drives the encrypted 16-byte keepalive even when there is no media.
    /// Both peers run this receive loop. Sending remains available on the same transport.
    pub async fn recv_session(&mut self, session: &mut Session) -> Result<TransportEvent> {
        session.set_route(self.current_route());
        loop {
            tokio::select! {
                _ = sleep_until(session.heartbeat_deadline().into()) => {
                    if let Some(ping) = session.poll_heartbeat(std::time::Instant::now())? {
                        self.send(ping).await?;
                    }
                }
                result = self.recv() => {
                    let bytes = result?;
                    let Ok(received) = session.receive(&bytes) else {
                        continue;
                    };
                    match received {
                        Received::Realtime(UdpChannel::UdpPing, bytes) => {
                            if let Ok(pong) = session.reply_heartbeat(&bytes) {
                                self.send(pong).await?;
                            }
                        }
                        Received::Realtime(UdpChannel::UdpPong, bytes) => {
                            if let Some(rtt) = session.heartbeat_rtt(&bytes, std::time::Instant::now()) {
                                return Ok(TransportEvent::RoundTrip(rtt));
                            }
                        }
                        message => return Ok(TransportEvent::Session(message)),
                    }
                }
            }
        }
    }

    /// Call after both peers have acknowledged draining the old route.
    pub fn release_drained_relay(&mut self) -> Result<()> {
        ensure!(self.direct.is_some(), "no replacement route");
        self.relay.take();
        Ok(())
    }

    pub async fn send(&self, datagram: Vec<u8>) -> Result<()> {
        ensure!(
            datagram.len() <= self.current_route().mtu(),
            "route MTU exceeded"
        );
        if let Some(path) = &self.direct {
            path.send(&datagram).await?;
        } else {
            self.relay
                .as_ref()
                .context("no active route")?
                .send(datagram)
                .await?;
        }
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Vec<u8>> {
        self.recv_datagram(false).await.map(|(bytes, _)| bytes)
    }

    pub async fn recv_for_roaming(&mut self) -> Result<(Vec<u8>, Option<SocketAddr>)> {
        self.recv_datagram(true).await
    }

    pub fn adopt_authenticated_peer(&mut self, peer: SocketAddr) {
        if let Some(path) = &mut self.direct {
            path.remote_addr = peer;
            path.kind = if is_lan_socket_addr(peer) {
                DirectKind::Lan
            } else if peer.is_ipv6() {
                DirectKind::Ipv6
            } else {
                DirectKind::Reflexive
            };
        }
    }

    async fn recv_datagram(&mut self, roaming: bool) -> Result<(Vec<u8>, Option<SocketAddr>)> {
        let mut buffer = [0; 1500];
        loop {
            let relay = async {
                match &mut self.relay {
                    Some(path) => path.recv().await,
                    None => std::future::pending().await,
                }
            };
            let direct = async {
                match &self.direct {
                    Some(path) => loop {
                        let (length, peer) = path.recv_from(&mut buffer).await?;
                        let changed = peer != path.remote_addr;
                        if (!changed || roaming) && !is_punch_control(&buffer[..length]) {
                            return Ok((buffer[..length].to_vec(), changed.then_some(peer)));
                        }
                    },
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                result = relay => {
                    if let Some(data) = result {
                        return Ok((data, None));
                    }
                    ensure!(self.direct.is_some(), "relay receive closed");
                    self.relay.take();
                }
                result = direct => return result,
            }
        }
    }
}

/// Runs at absolute 15-second intervals while a relay remains active.
pub struct HotUpgradeController {
    next: Instant,
    max_jitter: Duration,
}

impl HotUpgradeController {
    pub fn new(relay_started: Instant, max_jitter: Duration) -> Self {
        Self {
            next: relay_started + UPGRADE_INTERVAL,
            max_jitter,
        }
    }

    pub async fn run_coordinated(
        self,
        coordinator: &PunchCoordinator,
        candidates: &Candidates,
        validation_budget: Duration,
        event: watch::Sender<Option<DirectPath>>,
    ) -> io::Result<()> {
        let max_jitter = self.max_jitter;
        self.run(
            || coordinator.run_with_window(candidates, super::nat::LONG_PUNCH_WINDOW),
            |path| async move {
                coordinator
                    .validate_upgrade(&path, validation_budget, max_jitter)
                    .await
            },
            event,
        )
        .await
    }

    /// Probe once per interval and retain the same winning socket for three authenticated RTTs.
    /// The caller's validation future also coordinates readiness with the remote endpoint.
    pub async fn run<P, V>(
        mut self,
        mut punch: impl FnMut() -> P,
        mut validate: impl FnMut(DirectPath) -> V,
        event: watch::Sender<Option<DirectPath>>,
    ) -> io::Result<()>
    where
        P: std::future::Future<Output = Option<DirectPath>>,
        V: std::future::Future<Output = Option<[Duration; 3]>>,
    {
        loop {
            tokio::select! {
                _ = event.closed() => return Ok(()),
                _ = sleep_until(self.next) => {}
            }
            self.next += UPGRADE_INTERVAL;
            while self.next < Instant::now() {
                self.next += UPGRADE_INTERVAL;
            }
            let path = tokio::select! {
                _ = event.closed() => return Ok(()),
                path = punch() => path,
            };
            let Some(path) = path else {
                continue;
            };
            let samples = tokio::select! {
                _ = event.closed() => return Ok(()),
                samples = validate(path.clone()) => samples,
            };
            let Some(samples) = samples else {
                continue;
            };
            let min = samples.iter().min().expect("three RTT samples");
            let max = samples.iter().max().expect("three RTT samples");
            if max.saturating_sub(*min) <= self.max_jitter {
                event.send(Some(path)).map_err(io::Error::other)?;
                return Ok(());
            }
        }
    }
}
