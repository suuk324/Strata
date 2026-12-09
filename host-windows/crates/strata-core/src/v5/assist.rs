use std::collections::VecDeque;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use lumadesk_proto::{
    crypto::{derive_v5_pin_key, random_bytes, verify_ed25519_bytes, HostIdentity},
    signaling::{mqtt311, DEFAULT_EMQX_WSS_URL},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        http::{HeaderValue, Uri},
        Message,
    },
    MaybeTlsStream, WebSocketStream,
};
use zeroize::Zeroizing;

use super::{
    nat::{probe_default_nat, probe_nat, DirectPath, PunchCoordinator, LONG_PUNCH_WINDOW},
    relay::{ConnectionPath, HotUpgradeController, MigratingRoute, TurnNode, TurnTransportRace},
    session::{Role as SessionRole, Route, Session},
    signal::{
        Candidates, Mapping, NatProfile, PendingOffer, PunchUpdate, StreamProfile, V5Signal,
    },
    udp::{DualUdp, NetworkInventory},
};

const MAX_SIGNAL_ROOM_BYTES: usize = 8192;
const ASSIST_ENVELOPE_MAX_AGE_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssistRole {
    Host,
    Controller,
}

impl AssistRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Controller => "controller",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssistSignaling {
    /// Cloudflare Worker `SignalRoom` WebSocket origin (e.g. `wss://...` or `ws://127.0.0.1:...`).
    Worker(String),
    /// Public or custom MQTT-over-WSS broker (empty defaults to `DEFAULT_EMQX_WSS_URL`).
    Emqx(String),
}

impl Default for AssistSignaling {
    fn default() -> Self {
        Self::Emqx(DEFAULT_EMQX_WSS_URL.into())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AssistSignalEnvelope {
    pub v: u32,
    pub ts: u64,
    pub seq: u64,
    pub sender: String,
    pub session: String,
    pub ct_b64: String,
    pub sig_b64: String,
}

pub fn valid_device_code(code: &str) -> bool {
    code.len() == 9 && code.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn valid_assist_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Derives the 24-hex-char hidden signaling room ID from the 9-digit device code without
/// leaking the plaintext device code on the wire or in Worker/MQTT paths.
pub fn assist_room_id(device_code: &str) -> Result<String> {
    ensure!(
        valid_device_code(device_code),
        "device code must be 9 digits"
    );
    let mut hasher = Sha256::new();
    hasher.update(b"strata-v5-assist-room-v1:");
    hasher.update(device_code.as_bytes());
    let digest = hasher.finalize();
    Ok(hex::encode(&digest[..12]))
}

pub fn assist_mqtt_topics(room_id: &str) -> Result<(String, String)> {
    ensure!(
        room_id.len() == 24
            && room_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid assist room ID"
    );
    Ok((
        format!("strata/assist/v1/{room_id}/c2h"),
        format!("strata/assist/v1/{room_id}/h2c"),
    ))
}

pub fn assist_worker_room_url(worker_url: &str, room_id: &str) -> Result<String> {
    ensure!(
        room_id.len() == 24
            && room_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid assist room ID"
    );
    let uri: Uri = worker_url.trim().parse().context("invalid signaling URL")?;
    let authority = uri.authority().context("signaling URL missing host")?;
    ensure!(
        !authority.as_str().contains('@'),
        "signaling URL must not contain userinfo"
    );
    let scheme = match uri.scheme_str() {
        Some("https" | "wss") => "wss",
        Some("http" | "ws")
            if matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]") =>
        {
            "ws"
        }
        _ => anyhow::bail!("signaling URL must use TLS"),
    };
    let base_path = uri.path().trim_end_matches('/');
    let query = uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    Ok(format!("{scheme}://{authority}{base_path}/{room_id}{query}"))
}

pub fn assist_pin_salt(device_code: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"strata-v5-assist-pin-salt-v1:");
    hasher.update(device_code.as_bytes());
    hasher.finalize()[..16]
        .try_into()
        .expect("16-byte assist PIN salt")
}

#[derive(Clone)]
pub struct AssistPinKey(Zeroizing<[u8; 32]>);

impl AssistPinKey {
    pub fn derive(device_code: &str, pin: &str) -> Result<Self> {
        ensure!(
            valid_device_code(device_code),
            "device code must be 9 digits"
        );
        let salt = assist_pin_salt(device_code);
        let key = Zeroizing::new(derive_v5_pin_key(pin.trim(), &salt)?);
        Ok(Self(key))
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new_from_slice(self.0.as_ref()).expect("32-byte AES-256 key")
    }

    fn aad(ts: u64, seq: u64, sender: &str, session: &str) -> String {
        format!("strata-v5-assist-v2:{ts}:{seq}:{sender}:{session}")
    }

    pub fn seal(
        &self,
        sender: AssistRole,
        session_hex: &str,
        signal: &V5Signal,
        host_identity: Option<&HostIdentity>,
    ) -> Result<AssistSignalEnvelope> {
        let ts = now_unix();
        let seq = u64::from_le_bytes(random_bytes::<8>()) | 1;
        let nonce = random_bytes::<12>();
        let plaintext = Zeroizing::new(serde_json::to_vec(signal)?);
        let aad = Self::aad(ts, seq, sender.as_str(), session_hex);
        let ct = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("assist AES-256-GCM encryption failed"))?;
        let mut raw = Vec::with_capacity(12 + ct.len());
        raw.extend_from_slice(&nonce);
        raw.extend_from_slice(&ct);
        let sig_b64 = match sender {
            AssistRole::Host => {
                let id = host_identity.context("host identity required to sign assist envelope")?;
                STANDARD.encode(id.sign_bytes(&raw))
            }
            AssistRole::Controller => String::new(),
        };
        let env = AssistSignalEnvelope {
            v: 2,
            ts,
            seq,
            sender: sender.as_str().into(),
            session: session_hex.into(),
            ct_b64: STANDARD.encode(&raw),
            sig_b64,
        };
        ensure!(
            serde_json::to_vec(&env)?.len() <= MAX_SIGNAL_ROOM_BYTES,
            "assist signaling envelope exceeds SignalRoom limit"
        );
        Ok(env)
    }

    pub fn open(
        &self,
        expected_sender: AssistRole,
        expected_session: Option<&str>,
        env: &AssistSignalEnvelope,
        max_age_secs: u64,
    ) -> Result<V5Signal> {
        ensure!(env.v == 2, "unsupported assist envelope version");
        ensure!(
            now_unix().abs_diff(env.ts) <= max_age_secs,
            "assist signaling envelope expired"
        );
        ensure!(
            env.sender == expected_sender.as_str(),
            "unexpected assist envelope sender"
        );
        if let Some(session) = expected_session {
            ensure!(env.session == session, "assist envelope session mismatch");
        }
        ensure!(
            (expected_sender == AssistRole::Host) == !env.sig_b64.is_empty(),
            "invalid assist envelope role signature presence"
        );
        let raw = STANDARD.decode(&env.ct_b64)?;
        ensure!(raw.len() >= 28, "truncated assist envelope");
        let (nonce, ct) = raw.split_at(12);
        let aad = Self::aad(env.ts, env.seq, &env.sender, &env.session);
        let plaintext = Zeroizing::new(
            self.cipher()
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: ct,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| anyhow!("assist envelope authentication failed"))?,
        );
        let signal: V5Signal = serde_json::from_slice(&plaintext)?;
        if expected_sender == AssistRole::Host {
            if let V5Signal::SessionAnswer(ref answer) = signal {
                let sig_vec = STANDARD.decode(&env.sig_b64)?;
                let sig: [u8; 64] = sig_vec
                    .try_into()
                    .map_err(|_| anyhow!("invalid assist Ed25519 signature length"))?;
                verify_ed25519_bytes(&answer.host_ed25519_pub, &raw, &sig)?;
            }
        }
        Ok(signal)
    }
}

enum TransportKind {
    Worker,
    Mqtt {
        publish_topic: String,
        subscribe_topic: String,
    },
}

pub struct AssistRoomClient {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    kind: TransportKind,
    buffered: VecDeque<AssistSignalEnvelope>,
    pending_pong: Option<Vec<u8>>,
}

#[allow(deprecated)] // Explicitly uses ring TLS provider without process-global state.
fn rustls_connector() -> tokio_tungstenite::Connector {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(config))
}

impl AssistRoomClient {
    pub async fn connect(
        signaling: &AssistSignaling,
        device_code: &str,
        role: AssistRole,
    ) -> Result<Self> {
        let room_id = assist_room_id(device_code)?;
        let (endpoint, kind) = match signaling {
            AssistSignaling::Worker(base) => {
                (assist_worker_room_url(base, &room_id)?, TransportKind::Worker)
            }
            AssistSignaling::Emqx(url) => {
                let broker = if url.trim().is_empty() {
                    DEFAULT_EMQX_WSS_URL.to_owned()
                } else {
                    url.trim().to_owned()
                };
                let (c2h, h2c) = assist_mqtt_topics(&room_id)?;
                let (publish_topic, subscribe_topic) = match role {
                    AssistRole::Host => (h2c, c2h),
                    AssistRole::Controller => (c2h, h2c),
                };
                (
                    broker,
                    TransportKind::Mqtt {
                        publish_topic,
                        subscribe_topic,
                    },
                )
            }
        };

        let mut request = endpoint.as_str().into_client_request()?;
        match kind {
            TransportKind::Worker => {
                let header = match role {
                    AssistRole::Host => "host",
                    AssistRole::Controller => "client",
                };
                request
                    .headers_mut()
                    .insert("X-Strata-Signal-Role", HeaderValue::from_static(header));
            }
            TransportKind::Mqtt { .. } => {
                request
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
            }
        }

        let (mut socket, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async_tls_with_config(
                request,
                None,
                false,
                Some(rustls_connector()),
            ),
        )
        .await
        .map_err(|_| anyhow!("assist signaling connect timeout"))??;

        let mut buffered = VecDeque::new();
        if let TransportKind::Mqtt {
            ref subscribe_topic,
            ..
        } = kind
        {
            let nonce: [u8; 4] = random_bytes();
            let client_id = format!(
                "strata-assist-{}-{:02x}{:02x}{:02x}{:02x}",
                role.as_str(),
                nonce[0],
                nonce[1],
                nonce[2],
                nonce[3]
            );
            socket
                .send(Message::Binary(mqtt311::build_connect(&client_id)))
                .await?;
            match tokio::time::timeout(Duration::from_secs(6), socket.next()).await {
                Ok(Some(Ok(Message::Binary(ack)))) if ack.as_slice() == [0x20, 0x02, 0, 0] => {}
                _ => return Err(anyhow!("assist MQTT CONNACK failed")),
            }
            socket
                .send(Message::Binary(mqtt311::build_subscribe(1, subscribe_topic)))
                .await?;
            let suback_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let mut subacked = false;
            while !subacked {
                let rem = suback_deadline.saturating_duration_since(tokio::time::Instant::now());
                ensure!(!rem.is_zero(), "assist MQTT SUBACK timeout");
                let frame = tokio::time::timeout(rem, socket.next())
                    .await
                    .map_err(|_| anyhow!("assist MQTT SUBACK timeout"))?
                    .context("assist MQTT closed before SUBACK")??;
                if let Message::Binary(raw) = frame {
                    for pkt in mqtt311::parse_packets(&raw) {
                        match pkt {
                            mqtt311::MqttPacket::SubAck { packet_id: 1 } => subacked = true,
                            mqtt311::MqttPacket::Publish { topic, payload }
                                if topic == *subscribe_topic =>
                            {
                                if let Ok(env) =
                                    serde_json::from_slice::<AssistSignalEnvelope>(&payload)
                                {
                                    buffered.push_back(env);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        Ok(Self {
            socket,
            kind,
            buffered,
            pending_pong: None,
        })
    }

    pub async fn send_envelope(&mut self, env: &AssistSignalEnvelope) -> Result<()> {
        let msg = match &self.kind {
            TransportKind::Worker => Message::Text(serde_json::to_string(env)?),
            TransportKind::Mqtt { publish_topic, .. } => {
                let json = serde_json::to_vec(env)?;
                Message::Binary(mqtt311::build_publish(publish_topic, &json, false))
            }
        };
        tokio::time::timeout(Duration::from_secs(4), self.socket.send(msg)).await??;
        Ok(())
    }

    pub async fn send_keepalive(&mut self) -> Result<()> {
        ensure!(self.pending_pong.is_none(), "assist signaling keepalive timed out");
        let (msg, expected) = match &self.kind {
            TransportKind::Worker => {
                let challenge = lumadesk_proto::crypto::random_bytes::<8>().to_vec();
                (Message::Ping(challenge.clone()), challenge)
            }
            TransportKind::Mqtt { .. } => (Message::Binary(mqtt311::build_pingreq().to_vec()), Vec::new()),
        };
        tokio::time::timeout(Duration::from_secs(4), self.socket.send(msg)).await??;
        self.pending_pong = Some(expected);
        Ok(())
    }

    pub async fn recv_envelope(&mut self) -> Result<AssistSignalEnvelope> {
        loop {
            if let Some(env) = self.buffered.pop_front() {
                return Ok(env);
            }
            let frame = self
                .socket
                .next()
                .await
                .context("assist signaling stream closed")??;
            match (&self.kind, frame) {
                (TransportKind::Worker, Message::Text(text)) => {
                    if text.len() <= MAX_SIGNAL_ROOM_BYTES {
                        if let Ok(env) = serde_json::from_str::<AssistSignalEnvelope>(&text) {
                            return Ok(env);
                        }
                    }
                }
                (TransportKind::Mqtt { subscribe_topic, .. }, Message::Binary(raw)) => {
                    for pkt in mqtt311::parse_packets(&raw) {
                        if matches!(pkt, mqtt311::MqttPacket::PingResp) {
                            self.pending_pong = None;
                        }
                        if let mqtt311::MqttPacket::Publish { topic, payload } = pkt {
                            if topic == *subscribe_topic && payload.len() <= MAX_SIGNAL_ROOM_BYTES {
                                if let Ok(env) =
                                    serde_json::from_slice::<AssistSignalEnvelope>(&payload)
                                {
                                    self.buffered.push_back(env);
                                }
                            }
                        }
                    }
                }
                (TransportKind::Worker, Message::Pong(payload))
                    if self.pending_pong.as_deref() == Some(payload.as_slice()) =>
                {
                    self.pending_pong = None;
                }
                (_, Message::Ping(p)) => {
                    tokio::time::timeout(Duration::from_secs(4), self.socket.send(Message::Pong(p))).await??;
                }
                (_, Message::Close(_)) => anyhow::bail!("assist signaling closed by peer"),
                _ => {}
            }
        }
    }
}

pub struct AssistConnectConfig {
    pub device_code: String,
    pub pin: Zeroizing<String>,
    pub controller_id: String,
    pub identity: HostIdentity,
    pub signaling: AssistSignaling,
    pub stream_profile: StreamProfile,
    pub local_turn: Option<TurnNode>,
    pub cloudflare_turn: Option<TurnNode>,
    pub stun_servers: Option<Vec<SocketAddr>>,
    pub stun_timeout: Duration,
    pub offer_timeout: Duration,
    pub upnp_candidates: Vec<SocketAddrV4>,
    pub network_inventory: Option<NetworkInventory>,
}

struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

pub struct AssistConnection {
    pub session: Session,
    pub route: MigratingRoute,
    pub negotiated_profile: StreamProfile,
    pub host_ed25519_pub: [u8; 32],
    pub peer_candidates: Candidates,
    pub upgrade_rx: watch::Receiver<Option<DirectPath>>,
    _upgrade_task: Option<AbortOnDrop>,
}

fn build_assist_turn_race(
    advertised: &[TurnNode],
    local_turn: Option<TurnNode>,
    cloudflare_turn: Option<TurnNode>,
) -> TurnTransportRace {
    let mut nodes: Vec<TurnNode> = Vec::new();
    for node in advertised
        .iter()
        .cloned()
        .chain(local_turn)
        .chain(cloudflare_turn)
    {
        if node.valid() && !nodes.contains(&node) {
            nodes.push(node);
        }
    }
    let mut iter = nodes.into_iter();
    TurnTransportRace {
        custom: iter.next(),
        cloudflare: iter.next(),
        transaction_timeout: Duration::from_secs(3),
    }
}

/// Reusable controller-side Mode 5 remote assistance entrypoint:
/// connects to the device-code-derived room, authenticates with the 6-digit one-time PIN
/// via PBKDF2-HMAC-SHA256 + AES-256-GCM, executes T0+T1 PunchCoordinator + 900ms TURN
/// fallback + 15s hot upgrade, and returns an authenticated v5 `Session` + `MigratingRoute`.
pub async fn connect_assist(config: AssistConnectConfig) -> Result<AssistConnection> {
    ensure!(
        valid_device_code(&config.device_code),
        "device code must be 9 digits"
    );
    ensure!(
        valid_assist_id(&config.controller_id),
        "invalid controller device ID"
    );
    let device_code = config.device_code.clone();
    let pin = config.pin.clone();
    let pin_key = tokio::task::spawn_blocking(move || AssistPinKey::derive(&device_code, &pin))
        .await
        .context("assist PIN key derivation panicked")??;

    let mut room = AssistRoomClient::connect(
        &config.signaling,
        &config.device_code,
        AssistRole::Controller,
    )
    .await?;

    let udp = Arc::new(match config.network_inventory {
        Some(inv) => DualUdp::bind_with_inventory(0, inv)?,
        None => DualUdp::bind(0)?,
    });
    let mut candidates = udp.inventory().candidates(udp.local_port()?);
    for upnp in config.upnp_candidates {
        if !candidates.upnp_v4.contains(&upnp) {
            candidates.upnp_v4.push(upnp);
        }
    }

    let measurement = match &config.stun_servers {
        Some(servers) if servers.is_empty() => None,
        Some(servers) => Some(probe_nat(&udp, servers, config.stun_timeout).await),
        None => Some(probe_default_nat(&udp, config.stun_timeout).await),
    };
    let local_nat = measurement
        .as_ref()
        .and_then(|m| m.profile)
        .unwrap_or(NatProfile {
            mapping: Mapping::Symmetric,
            port_stride: None,
        });
    if let Some(mut measurement) = measurement {
        measurement.samples.sort_unstable_by_key(|s| s.rtt);
        for sample in measurement.samples {
            if let SocketAddr::V4(endpoint) = sample.mapped {
                if !candidates.srflx_v4.contains(&endpoint) {
                    candidates.srflx_v4.push(endpoint);
                }
            }
        }
    }

    let pending = PendingOffer::new(
        &config.identity,
        config.controller_id.clone(),
        local_nat,
        candidates,
        config.stream_profile.clone(),
    )?;
    let session_id = pending.offer().session_id;
    let session_hex = hex::encode(session_id);
    let offer_env = pin_key.seal(
        AssistRole::Controller,
        &session_hex,
        &V5Signal::SessionOffer(pending.offer().clone()),
        None,
    )?;
    room.send_envelope(&offer_env).await?;

    let answer = tokio::time::timeout(config.offer_timeout, async {
        loop {
            let env = room.recv_envelope().await?;
            let Ok(V5Signal::SessionAnswer(answer)) = pin_key.open(
                AssistRole::Host,
                Some(&session_hex),
                &env,
                ASSIST_ENVELOPE_MAX_AGE_SECS,
            ) else {
                continue;
            };
            return Ok::<_, anyhow::Error>(answer);
        }
    })
    .await
    .map_err(|_| anyhow!("assist SessionAnswer timed out (wrong/expired PIN or host offline)"))??;

    let host_ed25519_pub = answer.host_ed25519_pub;
    let punch_token = pending.offer().punch_token;
    let peer_mapping = answer.nat_profile.mapping;
    let peer_candidates = answer.candidates.clone();
    let negotiated_profile = answer.negotiated_profile.clone();
    let advertised_turns = answer.turn_servers.clone();
    let keys = pending.finish(&answer, &host_ed25519_pub)?;

    let coordinator = Arc::new(PunchCoordinator {
        udp,
        auth: keys.punch_authenticator(punch_token),
        controller: true,
        local_mapping: local_nat.mapping,
        peer_mapping,
    });
    let race = build_assist_turn_race(&advertised_turns, config.local_turn, config.cloudflare_turn);
    let has_turn = race.custom.is_some() || race.cloudflare.is_some();
    let started = tokio::time::Instant::now();
    let choice = if has_turn {
        let direct = coordinator.run(&peer_candidates);
        let relay = race.activate(started);
        tokio::pin!(direct, relay);
        tokio::select! {
            biased;
            Some(path) = &mut direct => ConnectionPath::Direct(path),
            relay = &mut relay => ConnectionPath::Relay(relay?),
        }
    } else {
        let direct = tokio::time::timeout(
            Duration::from_secs(8),
            coordinator.run_with_window(&peer_candidates, LONG_PUNCH_WINDOW),
        )
        .await
        .map_err(|_| anyhow!("直连穿透超时（8s）且未配置 TURN 中继"))?
        .ok_or_else(|| anyhow!("未能建立 P2P 直连且无可用 TURN 中继"))?;
        ConnectionPath::Direct(direct)
    };

    let (upgrade_tx, upgrade_rx) = watch::channel(None);
    let mut upgrade_task = None;
    let mut session = Session::new(
        session_id,
        negotiated_profile.mode,
        Route::Wan,
        SessionRole::Controller,
        keys,
    );

    let route = match choice {
        ConnectionPath::Direct(path) => {
            let route = MigratingRoute::direct(path);
            session.set_route(route.current_route());
            route
        }
        ConnectionPath::Relay(allocation) => {
            let SocketAddr::V4(endpoint) = allocation.relayed_addr else {
                anyhow::bail!("assist TURN relay requires IPv4 allocation");
            };
            let update = V5Signal::PunchUpdate(PunchUpdate {
                session_id,
                candidates: Candidates {
                    relay_v4: vec![endpoint],
                    ..Candidates::default()
                },
            });
            let update_env = pin_key.seal(AssistRole::Controller, &session_hex, &update, None)?;
            room.send_envelope(&update_env).await?;

            let remote_relay = if let Some(addr) = peer_candidates.relay_v4.first().copied() {
                addr
            } else {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let env = room.recv_envelope().await?;
                        let Ok(V5Signal::PunchUpdate(update)) = pin_key.open(
                            AssistRole::Host,
                            Some(&session_hex),
                            &env,
                            ASSIST_ENVELOPE_MAX_AGE_SECS,
                        ) else {
                            continue;
                        };
                        if update.session_id == session_id {
                            if let Some(addr) = update.candidates.relay_v4.first().copied() {
                                return Ok::<_, anyhow::Error>(addr);
                            }
                        }
                    }
                })
                .await
                .map_err(|_| anyhow!("host TURN relay candidate timed out"))??
            };

            let route = MigratingRoute::new(allocation.attach(remote_relay.into()).await?);
            session.set_route(Route::Relay);
            let upgrade_coord = coordinator.clone();
            let upgrade_cands = peer_candidates.clone();
            upgrade_task = Some(AbortOnDrop(Some(tokio::spawn(async move {
                let _ = HotUpgradeController::new(
                    tokio::time::Instant::now(),
                    Duration::from_millis(6),
                )
                .run_coordinated(
                    &upgrade_coord,
                    &upgrade_cands,
                    Duration::from_millis(800),
                    upgrade_tx,
                )
                .await;
            }))));
            route
        }
    };
    session.set_route(route.current_route());

    Ok(AssistConnection {
        session,
        route,
        negotiated_profile,
        host_ed25519_pub,
        peer_candidates,
        upgrade_rx,
        _upgrade_task: upgrade_task,
    })
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_id_and_salt_hide_device_code() -> Result<()> {
        let room = assist_room_id("482910334")?;
        assert_eq!(room.len(), 24);
        assert!(room.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!room.contains("482910334"));
        assert_eq!(room, assist_room_id("482910334")?);
        assert_ne!(room, assist_room_id("482910335")?);
        assert!(assist_room_id("12345").is_err());

        let (c2h, h2c) = assist_mqtt_topics(&room)?;
        assert!(!c2h.contains("482910334"));
        assert!(!h2c.contains("482910334"));

        assert_eq!(
            assist_worker_room_url("wss://signal.example.com/", &room)?,
            format!("wss://signal.example.com/{room}")
        );
        assert_eq!(
            assist_worker_room_url("http://127.0.0.1:8787/prefix/", &room)?,
            format!("ws://127.0.0.1:8787/prefix/{room}")
        );
        assert!(assist_worker_room_url("http://remote.example.com", &room).is_err());
        Ok(())
    }
}
