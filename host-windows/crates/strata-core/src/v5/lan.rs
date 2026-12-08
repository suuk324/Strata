use std::net::SocketAddr;

use anyhow::{ensure, Context, Result};

use crate::group::{EnvelopeContext, GroupSecret};

use super::signal::V5Signal;

pub const MDNS_SERVICE: &str = "_strata-remote._udp.local.";
pub const LEGACY_MDNS_SERVICE: &str = "_lumadesk._udp.local.";
pub const LAN_PORT: u16 = 47990;

pub fn seal_group_signal(
    secret: &GroupSecret,
    sender: &str,
    recipient: &str,
    session: &str,
    signal: &V5Signal,
) -> Result<String> {
    secret.seal(
        &EnvelopeContext::Signal {
            sender,
            recipient,
            session,
        },
        signal,
    )
}

pub fn open_group_signal(
    secret: &GroupSecret,
    sender: &str,
    recipient: &str,
    session: &str,
    ciphertext: &str,
) -> Result<V5Signal> {
    secret.open(
        &EnvelopeContext::Signal {
            sender,
            recipient,
            session,
        },
        ciphertext,
    )
}

pub async fn resolve_manual(endpoint: &str) -> Result<Vec<SocketAddr>> {
    let addresses: Vec<_> = tokio::net::lookup_host(endpoint).await?.collect();
    ensure!(
        !addresses.is_empty() && addresses.iter().all(|addr| addr.port() != 0),
        "invalid direct endpoint"
    );
    Ok(addresses)
}
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use lumadesk_proto::{
    crypto::{derive_v5_pin_key, random_bytes, HostIdentity},
    media::UdpChannel,
};
use sha2::Sha256;
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    net::UdpSocket,
    time::{timeout_at, Instant},
};
use zeroize::Zeroizing;

use super::{
    session::{Received, Role, Route, Session},
    signal::{accept_offer, Candidates, NatProfile, PendingOffer, StreamProfile},
};

const RETRY: Duration = Duration::from_millis(30);
const PIN_LIFETIME: Duration = Duration::from_secs(120);
const MAX_PIN_FAILURES: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryMetadata {
    pub device_id: String,
    pub identity_key: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct DiscoveryRecord {
    pub instance: String,
    pub metadata: DiscoveryIdentity,
    pub addresses: Vec<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryIdentity {
    V5(DiscoveryMetadata),
    Legacy {
        host_id: String,
        fingerprint: Option<String>,
    },
}

impl DiscoveryMetadata {
    /// TXT fields can be passed to mdns-sd ServiceInfo and read from ServiceResolved.
    pub fn encode_txt(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("v".into(), "5".into()),
            ("device_id".into(), self.device_id.clone()),
            ("ed25519".into(), hex::encode(self.identity_key)),
        ])
    }

    pub fn decode_txt(service: &str, fields: &BTreeMap<String, String>) -> Result<Self> {
        ensure!(
            service.eq_ignore_ascii_case(MDNS_SERVICE)
                || service.eq_ignore_ascii_case(LEGACY_MDNS_SERVICE),
            "unexpected mDNS service"
        );
        let id = fields
            .get("device_id")
            .ok_or_else(|| anyhow::anyhow!("missing device ID"))?;
        ensure!(valid_id(id), "invalid mDNS device ID");
        let key = fields
            .get("ed25519")
            .ok_or_else(|| anyhow::anyhow!("missing identity key"))?;
        let mut identity_key = [0; 32];
        hex::decode_to_slice(key, &mut identity_key)?;
        Ok(Self {
            device_id: id.clone(),
            identity_key,
        })
    }
}

impl DiscoveryRecord {
    pub fn from_resolved(
        service: &str,
        instance: String,
        port: u16,
        addresses: impl IntoIterator<Item = std::net::IpAddr>,
        fields: &BTreeMap<String, String>,
    ) -> Result<Self> {
        ensure!(port != 0, "invalid service port");
        let addresses = addresses
            .into_iter()
            .filter(|ip| !ip.is_multicast() && !ip.is_unspecified())
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        Ok(Self {
            instance,
            metadata: if service.eq_ignore_ascii_case(LEGACY_MDNS_SERVICE)
                && !fields.contains_key("ed25519")
            {
                let host_id = fields.get("host_id").context("missing legacy host ID")?;
                ensure!(valid_id(host_id), "invalid legacy host ID");
                DiscoveryIdentity::Legacy {
                    host_id: host_id.clone(),
                    fingerprint: fields.get("id_fp").cloned(),
                }
            } else {
                DiscoveryIdentity::V5(DiscoveryMetadata::decode_txt(service, fields)?)
            },
            addresses,
        })
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub struct OneTimePin {
    key: Zeroizing<[u8; 32]>,
    pub salt: [u8; 16],
    deadline: Instant,
    failures: u8,
    consumed: bool,
}

impl OneTimePin {
    /// Caller displays the six digits and publishes the public salt with the invitation.
    pub fn issue(now: Instant) -> (Zeroizing<String>, Self) {
        use rand::Rng;
        let pin = Zeroizing::new(format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000)));
        let salt = random_bytes();
        let key =
            Zeroizing::new(derive_v5_pin_key(&pin, &salt).expect("generated a six-digit PIN"));
        (
            pin,
            Self {
                key,
                salt,
                deadline: now + PIN_LIFETIME,
                failures: 0,
                consumed: false,
            },
        )
    }

    fn available(&self) -> bool {
        !self.consumed && self.failures < MAX_PIN_FAILURES && Instant::now() < self.deadline
    }

    fn verify(&mut self, nonce: &[u8; 32], proof: &[u8]) -> bool {
        if !self.available() {
            return false;
        }
        if pin_mac(&self.key, nonce, false).verify_slice(proof).is_ok() {
            self.consumed = true;
            true
        } else {
            self.failures += 1;
            false
        }
    }
}

fn pin_mac(key: &[u8; 32], nonce: &[u8; 32], host: bool) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("32-byte HMAC key");
    mac.update(b"strata-v5-assistance-proof");
    mac.update(&[u8::from(host)]);
    mac.update(nonce);
    mac
}

pub enum ControllerAuth<'a> {
    Group(&'a GroupSecret),
    /// A pinned host identity is required. The PIN proof never travels in plaintext.
    Pin {
        digits: &'a str,
        salt: [u8; 16],
    },
}

pub enum HostAuth<'a> {
    Group(&'a GroupSecret),
    Pin(&'a mut OneTimePin),
}

fn seal_handshake(
    secret: Option<&GroupSecret>,
    sender: &str,
    recipient: &str,
    id: &str,
    signal: &V5Signal,
) -> Result<Vec<u8>> {
    let mut wire = hex::decode(id)?;
    let body = if let Some(secret) = secret {
        URL_SAFE_NO_PAD.decode(seal_group_signal(secret, sender, recipient, id, signal)?)?
    } else {
        serde_json::to_vec(signal)?
    };
    wire.extend(body);
    ensure!(
        wire.len() <= Route::Lan.mtu(),
        "offline handshake exceeds LAN MTU"
    );
    Ok(wire)
}

fn open_handshake(
    secret: Option<&GroupSecret>,
    sender: &str,
    recipient: &str,
    raw: &[u8],
) -> Result<(String, V5Signal)> {
    let (id, body) = raw
        .split_at_checked(16)
        .context("truncated offline handshake")?;
    let id = hex::encode(id);
    let signal = if let Some(secret) = secret {
        open_group_signal(
            secret,
            sender,
            recipient,
            &id,
            &URL_SAFE_NO_PAD.encode(body),
        )?
    } else {
        serde_json::from_slice(body)?
    };
    Ok((id, signal))
}

pub struct OfflinePeer<'a> {
    pub local_id: &'a str,
    pub peer_id: &'a str,
    pub pinned_peer: [u8; 32],
}

pub struct EstablishedLan {
    pub session: Session,
    pub remote_addr: SocketAddr,
}

async fn receive_until(
    socket: &UdpSocket,
    peer: Option<SocketAddr>,
    deadline: Instant,
    buffer: &mut [u8],
) -> Result<(usize, SocketAddr)> {
    loop {
        let (length, addr) = timeout_at(deadline, socket.recv_from(buffer)).await??;
        if length <= Route::Lan.mtu() && peer.is_none_or(|peer| peer == addr) {
            return Ok((length, addr));
        }
    }
}

/// Initiates an offline handshake on a socket owned by this attempt. mDNS or a
/// manually resolved address supplies the peer endpoint and the pinned key.
pub async fn connect_offline(
    socket: &UdpSocket,
    remote: SocketAddr,
    peer: &OfflinePeer<'_>,
    pending: PendingOffer,
    auth: ControllerAuth<'_>,
    deadline: Instant,
) -> Result<EstablishedLan> {
    let id = pending.offer().session_id;
    let mode = pending.offer().initial_stream_profile.mode;
    ensure!(
        pending.offer().client_device_id == peer.local_id,
        "unexpected controller ID"
    );
    let encoded_id = hex::encode(id);
    let group = match auth {
        ControllerAuth::Group(secret) => Some(secret),
        _ => None,
    };
    let key = match auth {
        ControllerAuth::Pin { digits, salt } => {
            let digits = Zeroizing::new(digits.to_owned());
            Some(Zeroizing::new(
                timeout_at(
                    deadline,
                    tokio::task::spawn_blocking(move || derive_v5_pin_key(&digits, &salt)),
                )
                .await???,
            ))
        }
        _ => None,
    };
    let wire = seal_handshake(
        group,
        peer.local_id,
        peer.peer_id,
        &encoded_id,
        &V5Signal::SessionOffer(pending.offer().clone()),
    )?;
    let mut buffer = [0; 1500];
    let answer = 'offer: loop {
        ensure!(Instant::now() < deadline, "offline offer timed out");
        socket.send_to(&wire, remote).await?;
        let retry = deadline.min(Instant::now() + RETRY);
        while let Ok((length, _)) = receive_until(socket, Some(remote), retry, &mut buffer).await {
            if let Ok((received_id, V5Signal::SessionAnswer(answer))) =
                open_handshake(group, peer.peer_id, peer.local_id, &buffer[..length])
            {
                if received_id == encoded_id {
                    break 'offer answer;
                }
            }
        }
    };
    let keys = pending.finish(&answer, &peer.pinned_peer)?;
    let mut session = Session::new(id, mode, Route::Lan, Role::Controller, keys);
    let challenge = random_bytes::<32>();
    let mut proof = challenge.to_vec();
    if let Some(key) = key.as_ref() {
        proof.extend(pin_mac(key, &challenge, false).finalize().into_bytes());
    }
    let confirm = session.send_realtime(UdpChannel::PunchProbe, &proof)?;
    loop {
        ensure!(Instant::now() < deadline, "offline confirmation timed out");
        socket.send_to(&confirm, remote).await?;
        let retry = deadline.min(Instant::now() + RETRY);
        while let Ok((length, _)) = receive_until(socket, Some(remote), retry, &mut buffer).await {
            let Ok(Received::Realtime(UdpChannel::PunchProbe, response)) =
                session.receive(&buffer[..length])
            else {
                continue;
            };
            ensure!(
                response.get(..32) == Some(&challenge),
                "offline confirmation mismatch"
            );
            if let Some(key) = key.as_ref() {
                ensure!(
                    pin_mac(key, &challenge, true)
                        .verify_slice(&response[32..])
                        .is_ok(),
                    "assistance confirmation rejected"
                );
            } else {
                ensure!(response.len() == 32, "invalid group confirmation");
            }
            return Ok(EstablishedLan {
                session,
                remote_addr: remote,
            });
        }
    }
}

/// Accepts one peer on a socket dedicated to this attempt. The invitation state
/// must be reused across attempts so changing the source IP cannot reset the PIN budget.
pub async fn accept_offline(
    socket: &UdpSocket,
    peer: &OfflinePeer<'_>,
    identity: &HostIdentity,
    mut auth: HostAuth<'_>,
    profile: StreamProfile,
    nat: NatProfile,
    deadline: Instant,
) -> Result<EstablishedLan> {
    let group = match &auth {
        HostAuth::Group(secret) => Some(*secret),
        HostAuth::Pin(pin) => {
            ensure!(pin.available(), "assistance invitation unavailable");
            None
        }
    };
    let mut buffer = [0; 1500];
    let (remote, offer_bytes, answer_bytes, mut session) = loop {
        let (length, remote) = receive_until(socket, None, deadline, &mut buffer).await?;
        let Ok((encoded_id, V5Signal::SessionOffer(offer))) =
            open_handshake(group, peer.peer_id, peer.local_id, &buffer[..length])
        else {
            continue;
        };
        if offer.client_device_id != peer.peer_id || hex::encode(offer.session_id) != encoded_id {
            continue;
        }
        let Ok((answer, keys)) = accept_offer(
            &offer,
            &peer.pinned_peer,
            identity,
            nat,
            Candidates::default(),
            profile.clone(),
        ) else {
            continue;
        };
        let answer_bytes = seal_handshake(
            group,
            peer.local_id,
            peer.peer_id,
            &encoded_id,
            &V5Signal::SessionAnswer(answer),
        )?;
        let session = Session::new(offer.session_id, profile.mode, Route::Lan, Role::Host, keys);
        break (remote, buffer[..length].to_vec(), answer_bytes, session);
    };
    socket.send_to(&answer_bytes, remote).await?;
    loop {
        let (length, _) = receive_until(socket, Some(remote), deadline, &mut buffer).await?;
        if buffer[..length] == offer_bytes {
            socket.send_to(&answer_bytes, remote).await?;
            continue;
        }
        let Ok(Received::Realtime(UdpChannel::PunchProbe, proof)) =
            session.receive(&buffer[..length])
        else {
            continue;
        };
        let challenge: [u8; 32] = proof
            .get(..32)
            .context("invalid offline proof")?
            .try_into()?;
        let mut response = challenge.to_vec();
        match &mut auth {
            HostAuth::Group(_) => ensure!(proof.len() == 32, "invalid group confirmation"),
            HostAuth::Pin(pin) => {
                ensure!(
                    pin.verify(&challenge, &proof[32..]),
                    "assistance PIN rejected"
                );
                response.extend(pin_mac(&pin.key, &challenge, true).finalize().into_bytes());
            }
        }
        let receipt = session.send_realtime(UdpChannel::PunchProbe, &response)?;
        // A second encrypted receipt handles a single lost final datagram.
        socket.send_to(&receipt, remote).await?;
        socket.send_to(&receipt, remote).await?;
        return Ok(EstablishedLan {
            session,
            remote_addr: remote,
        });
    }
}
