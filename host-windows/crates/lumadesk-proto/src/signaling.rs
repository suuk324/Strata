//! Existing Strata beacon and punch message formats.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::{hmac_sha256, random_bytes, verify_ed25519_bytes, HostIdentity, SessionCipher};
use crate::turn::TurnIceCredentials;

pub const DEFAULT_EMQX_WSS_URL: &str = "wss://broker-cn.emqx.io:8084/mqtt";

/// Legacy placeholder worker domains shipped in earlier releases that must be treated as empty
/// so clients fall back to the free built-in EMQX E2EE signaling channel.
pub const LEGACY_FAKE_WORKER_HOSTS: &[&str] = &[
    "signal.strata-remote.workers.dev",
    "signal.strata.example",
    "signal.lumadesk.workers.dev",
];

/// Trims a configured signaling worker URL and normalizes historical fake placeholder domains to `""`.
pub fn sanitize_worker_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    let host = if authority.starts_with('[') {
        authority
            .split_once(']')
            .map(|(h, _)| h.trim_start_matches('['))
            .unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    if LEGACY_FAKE_WORKER_HOSTS
        .iter()
        .any(|legacy| host.eq_ignore_ascii_case(legacy))
    {
        return String::new();
    }
    trimmed.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalEndpointBeacon {
    pub device_code: String,
    pub host_name: String,
    pub media_port: u16,
    pub ipv6_addrs: Vec<String>,
    pub stun_public_addr: Option<String>,
    pub lan_ipv4s: Vec<String>,
    #[serde(default)]
    pub mesh_ipv4s: Vec<String>,
    #[serde(default)]
    pub mac_addr: Option<String>,
    #[serde(default)]
    pub turn_relay_addr: Option<String>,
    #[serde(default)]
    pub turn_ice: Option<TurnIceCredentials>,
    #[serde(default)]
    pub upnp_public_addr: Option<String>,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalPunchOffer {
    pub client_id: String,
    pub client_candidates: Vec<String>,
    pub timestamp_unix: u64,
    #[serde(default)]
    pub client_symmetric: bool,
}

/// Encrypted zero-knowledge signaling envelope carried across untrusted relays (EMQX / CF / Gist).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedSignalEnvelope {
    pub v: u32,
    pub ts: u64,
    pub seq: u64,
    pub ct_b64: String,
    pub sig_b64: String,
}

/// Computes the hidden relay topic from the host's Ed25519 public key and 9-digit device code.
pub fn derive_hidden_topic(host_ed25519_pub: &[u8; 32], device_code: &str) -> String {
    let mac = hmac_sha256(host_ed25519_pub, format!("topic:{device_code}").as_bytes());
    format!("lumadesk/v2/{}", hex::encode(&mac[..12]))
}

/// Derives a symmetric AES-256-GCM key bound to the host identity key for signaling privacy.
fn derive_signal_cipher(host_ed25519_pub: &[u8; 32], device_code: &str) -> SessionCipher {
    let mut h = Sha256::new();
    h.update(b"lumadesk-signal-v2:");
    h.update(host_ed25519_pub);
    h.update(device_code.as_bytes());
    let mut key = [0u8; 32];
    key.copy_from_slice(&h.finalize());
    SessionCipher::new(&key)
}

pub fn seal_signal_envelope<T: Serialize>(
    identity: &HostIdentity,
    device_code: &str,
    payload: &T,
) -> Result<EncryptedSignalEnvelope> {
    let ts = now_unix();
    let seq = u64::from_le_bytes(random_bytes::<8>()) | 1;
    let pt = serde_json::to_vec(payload)?;
    let aad = format!("LD-SIG-V2:{ts}:{seq}");
    let cipher = derive_signal_cipher(&identity.public_bytes(), device_code);
    let ct = cipher.encrypt(0x05, 0x55, seq, aad.as_bytes(), &pt)?;
    let sig = identity.sign_bytes(&ct);
    Ok(EncryptedSignalEnvelope {
        v: 2,
        ts,
        seq,
        ct_b64: base64::engine::general_purpose::STANDARD.encode(ct),
        sig_b64: base64::engine::general_purpose::STANDARD.encode(sig),
    })
}

pub fn open_signal_envelope<T: for<'de> Deserialize<'de>>(
    host_ed25519_pub: &[u8; 32],
    device_code: &str,
    env: &EncryptedSignalEnvelope,
) -> Result<T> {
    open_signal_envelope_with_max_age(host_ed25519_pub, device_code, env, 30)
}

pub fn open_signal_envelope_with_max_age<T: for<'de> Deserialize<'de>>(
    host_ed25519_pub: &[u8; 32],
    device_code: &str,
    env: &EncryptedSignalEnvelope,
    max_age_secs: u64,
) -> Result<T> {
    let now = now_unix();
    if now.abs_diff(env.ts) > max_age_secs {
        return Err(anyhow!("signaling envelope expired (>{max_age_secs}s clock skew/replay)"));
    }
    let ct = base64::engine::general_purpose::STANDARD.decode(&env.ct_b64)?;
    let sig_vec = base64::engine::general_purpose::STANDARD.decode(&env.sig_b64)?;
    let sig: [u8; 64] = sig_vec
        .try_into()
        .map_err(|_| anyhow!("invalid Ed25519 signature length"))?;
    verify_ed25519_bytes(host_ed25519_pub, &ct, &sig)?;

    let aad = format!("LD-SIG-V2:{}:{}", env.ts, env.seq);
    let cipher = derive_signal_cipher(host_ed25519_pub, device_code);
    let pt = cipher.decrypt(0x05, 0x55, env.seq, aad.as_bytes(), &ct)?;
    Ok(serde_json::from_slice(&pt)?)
}

/// Seals a client-to-host `SignalPunchOffer` using the shared host-derived AES-256-GCM key.
pub fn seal_client_punch_offer(
    host_ed25519_pub: &[u8; 32],
    device_code: &str,
    offer: &SignalPunchOffer,
) -> Result<EncryptedSignalEnvelope> {
    let ts = now_unix();
    let seq = u64::from_le_bytes(random_bytes::<8>()) | 1;
    let pt = serde_json::to_vec(offer)?;
    let aad = format!("LD-PUNCH-V2:{ts}:{seq}");
    let cipher = derive_signal_cipher(host_ed25519_pub, device_code);
    let ct = cipher.encrypt(0x06, 0x56, seq, aad.as_bytes(), &pt)?;
    Ok(EncryptedSignalEnvelope {
        v: 2,
        ts,
        seq,
        ct_b64: base64::engine::general_purpose::STANDARD.encode(ct),
        sig_b64: String::new(),
    })
}

/// Opens a client-to-host `SignalPunchOffer` (authenticated AEAD + ±30s anti-replay).
pub fn open_client_punch_offer(
    host_ed25519_pub: &[u8; 32],
    device_code: &str,
    env: &EncryptedSignalEnvelope,
) -> Result<SignalPunchOffer> {
    let now = now_unix();
    if now.abs_diff(env.ts) > 30 {
        return Err(anyhow!("punch offer expired (>30s replay window)"));
    }
    let ct = base64::engine::general_purpose::STANDARD.decode(&env.ct_b64)?;
    let aad = format!("LD-PUNCH-V2:{}:{}", env.ts, env.seq);
    let cipher = derive_signal_cipher(host_ed25519_pub, device_code);
    let pt = cipher.decrypt(0x06, 0x56, env.seq, aad.as_bytes(), &ct)?;
    Ok(serde_json::from_slice(&pt)?)
}

/// Minimal pure-Rust MQTT 3.1.1 packet encoders for WSS signaling (`CONNECT`, `SUBSCRIBE`, `PUBLISH`, `PINGREQ`).
pub mod mqtt311 {
    pub fn encode_remaining_len(mut len: usize, out: &mut Vec<u8>) {
        loop {
            let mut byte = (len % 128) as u8;
            len /= 128;
            if len > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if len == 0 {
                break;
            }
        }
    }

    pub fn build_connect(client_id: &str) -> Vec<u8> {
        let mut body = Vec::new();
        // Protocol Name "MQTT" + Level 4 (3.1.1) + Clean Session (0x02) + KeepAlive 30s
        body.extend_from_slice(&[0x00, 0x04, b'M', b'Q', b'T', b'T', 0x04, 0x02, 0x00, 0x1E]);
        let cid = client_id.as_bytes();
        body.extend_from_slice(&(cid.len() as u16).to_be_bytes());
        body.extend_from_slice(cid);

        let mut pkt = vec![0x10];
        encode_remaining_len(body.len(), &mut pkt);
        pkt.extend_from_slice(&body);
        pkt
    }

    pub fn build_subscribe(packet_id: u16, topic: &str) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&packet_id.to_be_bytes());
        let tb = topic.as_bytes();
        body.extend_from_slice(&(tb.len() as u16).to_be_bytes());
        body.extend_from_slice(tb);
        body.push(0x00); // QoS 0

        let mut pkt = vec![0x82];
        encode_remaining_len(body.len(), &mut pkt);
        pkt.extend_from_slice(&body);
        pkt
    }

    pub fn build_publish(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
        let mut body = Vec::new();
        let tb = topic.as_bytes();
        body.extend_from_slice(&(tb.len() as u16).to_be_bytes());
        body.extend_from_slice(tb);
        body.extend_from_slice(payload);

        let header = if retain { 0x31 } else { 0x30 };
        let mut pkt = vec![header];
        encode_remaining_len(body.len(), &mut pkt);
        pkt.extend_from_slice(&body);
        pkt
    }

    pub fn build_pingreq() -> [u8; 2] {
        [0xC0, 0x00]
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MqttPacket {
        Publish { topic: String, payload: Vec<u8> },
        SubAck { packet_id: u16 },
        PingResp,
        Other(u8),
    }

    /// Parses one or more MQTT 3.1.1 packets from a single WebSocket binary frame,
    /// strictly honoring each packet's variable-length `Remaining Length` field so
    /// broker-coalesced `[SUBACK][PUBLISH]` or `[PUBLISH][PUBLISH]` frames never
    /// corrupt JSON payloads or drop trailing packets.
    pub fn parse_packets(raw: &[u8]) -> Vec<MqttPacket> {
        let mut packets = Vec::new();
        let mut pos = 0usize;
        while pos < raw.len() {
            let header = raw[pos];
            let pkt_type = header & 0xF0;
            pos += 1;
            let mut rem_len = 0usize;
            let mut shift = 0u32;
            let mut len_ok = false;
            while pos < raw.len() && shift <= 21 {
                let b = raw[pos];
                pos += 1;
                rem_len |= ((b & 0x7F) as usize) << shift;
                if (b & 0x80) == 0 {
                    len_ok = true;
                    break;
                }
                shift += 7;
            }
            if !len_ok || pos + rem_len > raw.len() {
                break;
            }
            let body = &raw[pos..pos + rem_len];
            pos += rem_len;
            match pkt_type {
                0x30 => {
                    let qos = (header >> 1) & 0x03;
                    if body.len() < 2 {
                        continue;
                    }
                    let topic_len = u16::from_be_bytes([body[0], body[1]]) as usize;
                    let mut idx = 2 + topic_len;
                    if idx > body.len() {
                        continue;
                    }
                    let topic = String::from_utf8_lossy(&body[2..idx]).to_string();
                    if qos > 0 {
                        idx += 2;
                        if idx > body.len() {
                            continue;
                        }
                    }
                    packets.push(MqttPacket::Publish {
                        topic,
                        payload: body[idx..].to_vec(),
                    });
                }
                0x90 => {
                    if body.len() >= 2 {
                        let packet_id = u16::from_be_bytes([body[0], body[1]]);
                        packets.push(MqttPacket::SubAck { packet_id });
                    }
                }
                0xD0 => packets.push(MqttPacket::PingResp),
                other => packets.push(MqttPacket::Other(other)),
            }
        }
        packets
    }

    pub fn extract_publish_payload(raw: &[u8]) -> Option<(String, Vec<u8>)> {
        parse_packets(raw).into_iter().find_map(|pkt| match pkt {
            MqttPacket::Publish { topic, payload } => Some((topic, payload)),
            _ => None,
        })
    }
}

#[cfg(test)]
mod mqtt_framing_tests {
    use super::mqtt311::{self, MqttPacket};

    #[test]
    fn parse_packets_splits_coalesced_suback_and_multiple_publishes() {
        let mut frame = Vec::new();
        // SUBACK for packet_id = 2 (type=0x90, rem_len=3, id=0x0002, granted_qos=0x00)
        frame.extend_from_slice(&[0x90, 0x03, 0x00, 0x02, 0x00]);
        frame.extend_from_slice(&mqtt311::build_publish("t/1", br#"{"type":"candidate"}"#, false));
        frame.extend_from_slice(&mqtt311::build_publish("t/2", br#"{"type":"prepare"}"#, false));
        frame.extend_from_slice(&[0xD0, 0x00]); // PINGRESP

        let parsed = mqtt311::parse_packets(&frame);
        assert_eq!(
            parsed,
            vec![
                MqttPacket::SubAck { packet_id: 2 },
                MqttPacket::Publish {
                    topic: "t/1".into(),
                    payload: br#"{"type":"candidate"}"#.to_vec(),
                },
                MqttPacket::Publish {
                    topic: "t/2".into(),
                    payload: br#"{"type":"prepare"}"#.to_vec(),
                },
                MqttPacket::PingResp,
            ]
        );
    }

    #[test]
    fn sanitize_worker_url_strips_legacy_fake_domains() {
        use super::sanitize_worker_url;
        assert_eq!(sanitize_worker_url(""), "");
        assert_eq!(sanitize_worker_url("   "), "");
        assert_eq!(sanitize_worker_url("https://signal.strata-remote.workers.dev"), "");
        assert_eq!(sanitize_worker_url("https://SIGNAL.STRATA.EXAMPLE/ws"), "");
        assert_eq!(sanitize_worker_url("wss://signal.lumadesk.workers.dev:443/"), "");
        assert_eq!(
            sanitize_worker_url("  https://my-custom.workers.dev/  "),
            "https://my-custom.workers.dev/"
        );
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
