use std::net::{SocketAddr, SocketAddrV4, SocketAddrV6};

use anyhow::{ensure, Result};
use lumadesk_proto::crypto::{
    random_bytes, verify_ed25519_bytes, EphemeralKeyPair, HostIdentity, SessionCipher,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::relay::TurnNode;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    Stream,
    Headless,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct StreamProfile {
    pub codec: String,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub bitrate_kbps: u32,
    pub hdr: bool,
    pub true_color_444: bool,
    pub full_range_sdr: bool,
    pub audio_enabled: bool,
    pub hardware_cursor: bool,
    pub scene_preset: String,
    pub mode: StreamMode,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Mapping {
    Cone,
    Symmetric,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct NatProfile {
    pub mapping: Mapping,
    pub port_stride: Option<i32>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Candidates {
    pub lan_v4: Vec<SocketAddrV4>,
    pub usb_v4: Vec<SocketAddrV4>,
    pub mesh_ips: Vec<SocketAddr>,
    pub global_v6: Vec<SocketAddrV6>,
    pub upnp_v4: Vec<SocketAddrV4>,
    pub srflx_v4: Vec<SocketAddrV4>,
    pub relay_v4: Vec<SocketAddrV4>,
}

impl Candidates {
    pub(crate) fn without_clat_lan(mut self) -> Self {
        self.lan_v4
            .retain(|addr| addr.ip().octets()[..3] != [192, 0, 0]);
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionOffer {
    pub session_id: [u8; 16],
    pub client_device_id: String,
    pub client_ed25519_pub: [u8; 32],
    pub client_x25519_pub: [u8; 32],
    pub client_sig: Vec<u8>,
    pub punch_token: [u8; 16],
    pub nat_profile: NatProfile,
    pub candidates: Candidates,
    pub initial_stream_profile: StreamProfile,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionAnswer {
    pub session_id: [u8; 16],
    pub accepted: bool,
    pub reject_reason: Option<String>,
    pub host_ed25519_pub: [u8; 32],
    pub host_x25519_pub: [u8; 32],
    pub host_sig: Vec<u8>,
    pub nat_profile: NatProfile,
    pub candidates: Candidates,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_servers: Vec<TurnNode>,
    pub negotiated_profile: StreamProfile,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PunchUpdate {
    pub session_id: [u8; 16],
    pub candidates: Candidates,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionClose {
    pub session_id: [u8; 16],
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum V5Signal {
    SessionOffer(SessionOffer),
    SessionAnswer(SessionAnswer),
    PunchUpdate(PunchUpdate),
    SessionClose(SessionClose),
}

pub struct PendingOffer {
    offer: SessionOffer,
    ephemeral: EphemeralKeyPair,
}

pub struct SessionKeys {
    pub(crate) c2s: SessionCipher,
    pub(crate) s2c: SessionCipher,
    punch_key: Zeroizing<[u8; 32]>,
}

impl SessionKeys {
    fn derive(ephemeral: &EphemeralKeyPair, peer: &[u8; 32], id: &[u8; 16]) -> Result<Self> {
        let (c2s, s2c) = ephemeral.derive_v5_keys(peer, id)?;
        Ok(Self {
            c2s: SessionCipher::new(&Zeroizing::new(c2s)),
            s2c: SessionCipher::new(&Zeroizing::new(s2c)),
            punch_key: Zeroizing::new(lumadesk_proto::crypto::hmac_sha256(
                &c2s,
                b"strata-v5-punch-auth",
            )),
        })
    }

    pub fn punch_authenticator(&self, token: [u8; 16]) -> super::nat::PunchAuthenticator {
        super::nat::PunchAuthenticator::new(*self.punch_key, token)
    }
}

fn offer_transcript(offer: &SessionOffer) -> Result<Vec<u8>> {
    let mut unsigned = offer.clone();
    unsigned.client_sig.clear();
    let mut bytes = b"strata-v5-offer\0".to_vec();
    serde_json::to_writer(&mut bytes, &unsigned)?;
    Ok(bytes)
}

fn answer_transcript(offer: &SessionOffer, answer: &SessionAnswer) -> Result<Vec<u8>> {
    let mut unsigned = answer.clone();
    unsigned.host_sig.clear();
    let mut bytes = b"strata-v5-answer\0".to_vec();
    bytes.extend(offer.session_id);
    bytes.extend(offer.client_x25519_pub);
    bytes.extend(answer.host_x25519_pub);
    bytes.extend(offer.punch_token);
    bytes.extend(offer.client_ed25519_pub);
    bytes.extend(&offer.client_sig);
    serde_json::to_writer(&mut bytes, &unsigned)?;
    Ok(bytes)
}

impl PendingOffer {
    pub fn new(
        identity: &HostIdentity,
        device_id: String,
        nat_profile: NatProfile,
        candidates: Candidates,
        profile: StreamProfile,
    ) -> Result<Self> {
        let ephemeral = EphemeralKeyPair::generate();
        let mut offer = SessionOffer {
            session_id: random_bytes(),
            client_device_id: device_id,
            client_ed25519_pub: identity.public_bytes(),
            client_x25519_pub: ephemeral.public,
            client_sig: Vec::new(),
            punch_token: random_bytes(),
            nat_profile,
            candidates: candidates.without_clat_lan(),
            initial_stream_profile: profile,
        };
        offer.client_sig = identity.sign_bytes(&offer_transcript(&offer)?).into();
        Ok(Self { offer, ephemeral })
    }

    pub fn offer(&self) -> &SessionOffer {
        &self.offer
    }

    pub fn finish(self, answer: &SessionAnswer, pinned_host: &[u8; 32]) -> Result<SessionKeys> {
        ensure!(
            answer.session_id == self.offer.session_id,
            "wrong v5 session"
        );
        ensure!(
            &answer.host_ed25519_pub == pinned_host,
            "unexpected host key"
        );
        verify_ed25519_bytes(
            pinned_host,
            &answer_transcript(&self.offer, answer)?,
            answer.host_sig.as_slice().try_into()?,
        )?;
        if !answer.accepted {
            if let Some(reason) = &answer.reject_reason {
                anyhow::bail!("v5 session rejected: {reason}");
            }
            anyhow::bail!("v5 session rejected");
        }
        ensure!(
            answer.negotiated_profile.mode == self.offer.initial_stream_profile.mode,
            "mode changed"
        );
        SessionKeys::derive(&self.ephemeral, &answer.host_x25519_pub, &answer.session_id)
    }
}

pub fn verify_offer_signature(offer: &SessionOffer) -> Result<()> {
    verify_ed25519_bytes(
        &offer.client_ed25519_pub,
        &offer_transcript(offer)?,
        offer.client_sig.as_slice().try_into()?,
    )
}

pub fn accept_offer(
    offer: &SessionOffer,
    pinned_client: &[u8; 32],
    identity: &HostIdentity,
    nat_profile: NatProfile,
    candidates: Candidates,
    negotiated_profile: StreamProfile,
) -> Result<(SessionAnswer, SessionKeys)> {
    accept_offer_with_turn(
        offer,
        pinned_client,
        identity,
        nat_profile,
        candidates,
        Vec::new(),
        negotiated_profile,
    )
}

pub fn accept_offer_with_turn(
    offer: &SessionOffer,
    pinned_client: &[u8; 32],
    identity: &HostIdentity,
    nat_profile: NatProfile,
    candidates: Candidates,
    turn_servers: Vec<TurnNode>,
    negotiated_profile: StreamProfile,
) -> Result<(SessionAnswer, SessionKeys)> {
    ensure!(
        &offer.client_ed25519_pub == pinned_client,
        "unexpected client key"
    );
    verify_ed25519_bytes(
        pinned_client,
        &offer_transcript(offer)?,
        offer.client_sig.as_slice().try_into()?,
    )?;
    ensure!(
        negotiated_profile.mode == offer.initial_stream_profile.mode,
        "mode changed"
    );
    let ephemeral = EphemeralKeyPair::generate();
    let mut answer = SessionAnswer {
        session_id: offer.session_id,
        accepted: true,
        reject_reason: None,
        host_ed25519_pub: identity.public_bytes(),
        host_x25519_pub: ephemeral.public,
        host_sig: Vec::new(),
        nat_profile,
        candidates: candidates.without_clat_lan(),
        turn_servers,
        negotiated_profile,
    };
    answer.host_sig = identity
        .sign_bytes(&answer_transcript(offer, &answer)?)
        .into();
    let keys = SessionKeys::derive(&ephemeral, &offer.client_x25519_pub, &offer.session_id)?;
    Ok((answer, keys))
}

pub fn reject_offer(
    offer: &SessionOffer,
    identity: &HostIdentity,
    reason: impl Into<String>,
    nat_profile: NatProfile,
    negotiated_profile: StreamProfile,
) -> Result<SessionAnswer> {
    verify_ed25519_bytes(
        &offer.client_ed25519_pub,
        &offer_transcript(offer)?,
        offer.client_sig.as_slice().try_into()?,
    )?;
    let ephemeral = EphemeralKeyPair::generate();
    let mut answer = SessionAnswer {
        session_id: offer.session_id,
        accepted: false,
        reject_reason: Some(reason.into()),
        host_ed25519_pub: identity.public_bytes(),
        host_x25519_pub: ephemeral.public,
        host_sig: Vec::new(),
        nat_profile,
        candidates: Candidates::default(),
        turn_servers: Vec::new(),
        negotiated_profile,
    };
    answer.host_sig = identity
        .sign_bytes(&answer_transcript(offer, &answer)?)
        .into();
    Ok(answer)
}
