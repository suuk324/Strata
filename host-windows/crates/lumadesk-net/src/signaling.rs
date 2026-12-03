//! Zero-Server 4-Mode Pluggable End-to-End Encrypted WAN Signaling (V5 M5):
//! 1. `emqx_cn_e2ee` (Default): `wss://broker-cn.emqx.io:8084/mqtt` (pure MQTT 3.1.1 over WSS)
//!    - Hidden HMAC-SHA256 topic: `lumadesk/v2/<hmac_hex_24>` (zero plaintext device_code leaked!)
//!    - Payload sealed with AES-256-GCM + Ed25519 signature + ±30s replay timestamp!
//! 2. `cloudflare_custom`: Self-hosted zero-cost Cloudflare Workers + Durable Objects (`workers/signal-worker/`)
//! 3. `github_gist`: Encrypted private GitHub Gist endpoint directory sync
//! 4. `direct_only`: Pure LAN / IPv6 / DDNS / EasyTier / Tailscale (zero external traffic)

use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use base64::Engine as _;
use lumadesk_proto::crypto::{
    hmac_sha256, random_bytes, verify_ed25519_bytes, HostIdentity, SessionCipher,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEFAULT_EMQX_WSS_URL: &str = "wss://broker-cn.emqx.io:8084/mqtt";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalEndpointBeacon {
    pub device_code: String,
    pub host_name: String,
    pub media_port: u16,
    pub ipv6_addrs: Vec<String>,
    pub stun_public_addr: Option<String>,
    pub lan_ipv4s: Vec<String>,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalPunchOffer {
    pub client_id: String,
    pub client_candidates: Vec<String>,
    pub timestamp_unix: u64,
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
    let now = now_unix();
    if now.abs_diff(env.ts) > 30 {
        return Err(anyhow!("signaling envelope expired (>30s clock skew/replay)"));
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
}

pub fn parse_candidate_addrs(strings: &[String]) -> Vec<SocketAddr> {
    strings
        .iter()
        .filter_map(|s| s.parse::<SocketAddr>().ok())
        .collect()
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
    fn signal_envelope_e2ee_signature_and_replay_guard() {
        let id = HostIdentity::generate();
        let code = "482910334";
        let topic = derive_hidden_topic(&id.public_bytes(), code);
        assert!(topic.starts_with("lumadesk/v2/"));
        assert!(!topic.contains(code), "hidden topic must NEVER expose plaintext device code");

        let beacon = SignalEndpointBeacon {
            device_code: code.to_string(),
            host_name: "RTX4060-PC".to_string(),
            media_port: 47990,
            ipv6_addrs: vec!["240e:1234::1".to_string()],
            stun_public_addr: Some("203.0.113.5:47990".to_string()),
            lan_ipv4s: vec!["10.100.221.43".to_string()],
            timestamp_unix: now_unix(),
        };

        let sealed = seal_signal_envelope(&id, code, &beacon).unwrap();
        let opened: SignalEndpointBeacon =
            open_signal_envelope(&id.public_bytes(), code, &sealed).unwrap();
        assert_eq!(opened.host_name, "RTX4060-PC");
        assert_eq!(opened.media_port, 47990);

        // Tampered timestamp (>30s skew) must be rejected
        let mut expired = sealed.clone();
        expired.ts = expired.ts.saturating_sub(120);
        assert!(open_signal_envelope::<SignalEndpointBeacon>(&id.public_bytes(), code, &expired).is_err());

        // MQTT 3.1.1 packet builders produce valid framing
        let conn = mqtt311::build_connect("ld-host-test");
        assert_eq!(conn[0], 0x10);
        let pub_pkt = mqtt311::build_publish(&topic, b"{}", true);
        assert_eq!(pub_pkt[0], 0x31);
    }
}
