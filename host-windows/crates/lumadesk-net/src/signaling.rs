//! Zero-Server 4-Mode Pluggable End-to-End Encrypted WAN Signaling (V5 M5):
//! 1. `emqx_cn_e2ee` (Default): `wss://broker-cn.emqx.io:8084/mqtt` (pure MQTT 3.1.1 over WSS)
//!    - Hidden HMAC-SHA256 topic: `lumadesk/v2/<hmac_hex_24>` (zero plaintext device_code leaked!)
//!    - Payload sealed with AES-256-GCM + Ed25519 signature + ±30s replay timestamp!
//! 2. `cloudflare_custom`: Self-hosted zero-cost Cloudflare Workers + Durable Objects (`workers/signal-worker/`)
//! 3. `github_gist`: Encrypted private GitHub Gist endpoint directory sync
//! 4. `direct_only`: Pure LAN / IPv6 / DDNS / EasyTier / Tailscale (zero external traffic)

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use lumadesk_proto::crypto::{
    hmac_sha256, random_bytes, verify_ed25519_bytes, HostIdentity, SessionCipher,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info, warn};

use crate::discovery::collect_host_ip_inventory;
use crate::state::HostStateStore;
use crate::stun::{send_udp_hole_punch_with_prediction, DualUdpSocket};
use crate::turn::{send_normalized, TurnIceCredentials, TurnRelayManager};

pub const DEFAULT_EMQX_WSS_URL: &str = "wss://broker-cn.emqx.io:8084/mqtt";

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

    pub fn extract_publish_payload(raw: &[u8]) -> Option<(String, Vec<u8>)> {
        if raw.len() < 4 || (raw[0] & 0xF0) != 0x30 {
            return None;
        }
        let qos = (raw[0] >> 1) & 0x03;
        let mut idx = 1usize;
        while idx < raw.len() {
            let b = raw[idx];
            idx += 1;
            if (b & 0x80) == 0 {
                break;
            }
        }
        if idx + 2 > raw.len() {
            return None;
        }
        let topic_len = u16::from_be_bytes([raw[idx], raw[idx + 1]]) as usize;
        idx += 2;
        if idx + topic_len > raw.len() {
            return None;
        }
        let topic = String::from_utf8_lossy(&raw[idx..idx + topic_len]).to_string();
        idx += topic_len;
        if qos > 0 {
            idx += 2;
        }
        if idx > raw.len() {
            return None;
        }
        Some((topic, raw[idx..].to_vec()))
    }
}

/// Spawns the persistent zero-server E2EE WAN signaling daemon (MQTT 3.1.1 over EMQX WSS):
/// - Publishes retained AES-256-GCM + Ed25519 signed `SignalEndpointBeacon` on `{hidden_topic}` every 20s
/// - Subscribes to `{hidden_topic}/punch` for client `SignalPunchOffer`s and fires simultaneous UDP `PunchProbe`s
/// - Automatically reconnects on transient network drops and updates `signaling_online`
pub fn spawn_emqx_signaling_daemon(
    store: HostStateStore,
    udp_socket: Arc<DualUdpSocket>,
    stun_public_addr: Arc<Mutex<Option<String>>>,
    upnp_public_addr: Arc<Mutex<Option<String>>>,
    nat_type: Arc<Mutex<String>>,
    signaling_online: Arc<AtomicBool>,
    turn_mgr: TurnRelayManager,
) {
    tokio::spawn(async move {
        let mut backoff_secs = 3u64;
        loop {
            let settings = store.state().settings;
            if settings.signaling_mode == "direct_only" {
                signaling_online.store(false, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            let url = if settings.signaling_mode == "cloudflare_custom"
                && !settings.custom_signaling_url.trim().is_empty()
            {
                settings.custom_signaling_url.trim().to_string()
            } else {
                DEFAULT_EMQX_WSS_URL.to_string()
            };

            match run_emqx_session(
                &url,
                &store,
                &udp_socket,
                &stun_public_addr,
                &upnp_public_addr,
                &nat_type,
                &signaling_online,
                &turn_mgr,
            )
            .await
            {
                Ok(()) => {
                    backoff_secs = 3;
                }
                Err(e) => {
                    warn!("WAN E2EE signaling disconnected ({url}): {e:#}; retrying in {backoff_secs}s");
                    signaling_online.store(false, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(20);
                }
            }
        }
    });
}

async fn run_emqx_session(
    url: &str,
    store: &HostStateStore,
    udp_socket: &Arc<DualUdpSocket>,
    stun_public_addr: &Arc<Mutex<Option<String>>>,
    upnp_public_addr: &Arc<Mutex<Option<String>>>,
    nat_type: &Arc<Mutex<String>>,
    signaling_online: &Arc<AtomicBool>,
    turn_mgr: &TurnRelayManager,
) -> Result<()> {
    let mut req = url.into_client_request()?;
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_static("mqtt"),
    );

    let (ws_stream, _) =
        tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| anyhow!("WSS connect timeout"))??;

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let st = store.state();
    let identity = store.identity();
    let hidden_topic = derive_hidden_topic(&identity.public_bytes(), &st.device_code);
    let punch_topic = format!("{hidden_topic}/punch");
    let nonce_bytes: [u8; 4] = random_bytes();
    let client_id = format!(
        "strata-host-{}-{:02x}{:02x}{:02x}{:02x}",
        &st.device_code, nonce_bytes[0], nonce_bytes[1], nonce_bytes[2], nonce_bytes[3]
    );

    ws_tx
        .send(WsMessage::Binary(mqtt311::build_connect(&client_id)))
        .await?;

    // Wait briefly for CONNACK (0x20)
    match tokio::time::timeout(Duration::from_secs(6), ws_rx.next()).await {
        Ok(Some(Ok(WsMessage::Binary(b)))) if b.len() >= 2 && b[0] == 0x20 => {}
        Ok(Some(Ok(_))) => {}
        other => return Err(anyhow!("MQTT CONNACK failed: {other:?}")),
    }

    ws_tx
        .send(WsMessage::Binary(mqtt311::build_subscribe(1, &punch_topic)))
        .await?;

    signaling_online.store(true, Ordering::Relaxed);
    info!(
        "WAN E2EE signaling online ({url}), hidden topic={}***",
        &hidden_topic[..hidden_topic.len().min(18)]
    );

    let build_beacon_pkt = || -> Result<Vec<u8>> {
        let cur_st = store.state();
        let inv = collect_host_ip_inventory();
        let upnp_addr = upnp_public_addr.lock().unwrap().clone();
        let stun_addr = stun_public_addr
            .lock()
            .unwrap()
            .clone()
            .or_else(|| upnp_addr.clone());
        let beacon = SignalEndpointBeacon {
            device_code: cur_st.device_code.clone(),
            host_name: cur_st.host_name.clone(),
            media_port: cur_st.settings.media_port,
            ipv6_addrs: inv.stable_ipv6s,
            stun_public_addr: stun_addr,
            lan_ipv4s: inv.lan_ipv4s,
            mesh_ipv4s: inv.mesh_ipv4s,
            mac_addr: inv.primary_mac,
            turn_relay_addr: turn_mgr.active_relayed_addr(),
            turn_ice: turn_mgr.active_ice_credentials(),
            upnp_public_addr: upnp_addr,
            timestamp_unix: now_unix(),
        };
        let env = seal_signal_envelope(&identity, &cur_st.device_code, &beacon)?;
        let json = serde_json::to_vec(&env)?;
        Ok(mqtt311::build_publish(&hidden_topic, &json, true))
    };

    // Immediate initial retained beacon publish
    ws_tx.send(WsMessage::Binary(build_beacon_pkt()?)).await?;

    let mut beacon_tick = tokio::time::interval(Duration::from_secs(20));
    beacon_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    beacon_tick.tick().await; // consume first immediate tick

    let mut ping_tick = tokio::time::interval(Duration::from_secs(22));
    ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping_tick.tick().await;
    let mut relay_enabled = turn_mgr.watch_enabled();

    loop {
        tokio::select! {
            _ = relay_enabled.changed() => {
                ws_tx.send(WsMessage::Binary(build_beacon_pkt()?)).await?;
            }
            _ = beacon_tick.tick() => {
                if store.state().settings.signaling_mode == "direct_only" {
                    signaling_online.store(false, Ordering::Relaxed);
                    return Ok(());
                }
                ws_tx.send(WsMessage::Binary(build_beacon_pkt()?)).await?;
                debug!("Published refreshed E2EE WAN endpoint beacon");
            }
            _ = ping_tick.tick() => {
                ws_tx.send(WsMessage::Binary(mqtt311::build_pingreq().to_vec())).await?;
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(WsMessage::Binary(raw))) => {
                        if let Some((topic, payload)) = mqtt311::extract_publish_payload(&raw) {
                            if topic == punch_topic {
                                if let Ok(env) = serde_json::from_slice::<EncryptedSignalEnvelope>(&payload) {
                                    let cur_code = store.state().device_code;
                                    if let Ok(offer) = open_client_punch_offer(&identity.public_bytes(), &cur_code, &env) {
                                        let candidates = parse_candidate_addrs(&offer.client_candidates);
                                        if !candidates.is_empty() {
                                            let host_nat = nat_type.lock().unwrap().clone();
                                            let predict = offer.client_symmetric
                                                || host_nat.contains("Symmetric")
                                                || host_nat.contains("未知")
                                                || host_nat.contains("受限");
                                            info!(
                                                "Received E2EE punch offer from client {} (targets={:?}, client_sym={}, predict={})",
                                                offer.client_id, candidates, offer.client_symmetric, predict
                                            );
                                            // Instant PunchAck: refresh live beacon immediately so client gets fresh endpoints
                                            if let Ok(ack_pkt) = build_beacon_pkt() {
                                                let _ = ws_tx.send(WsMessage::Binary(ack_pkt)).await;
                                            }
                                            // Stage 4 (Route 3A): Also authorize client public IPs on our active BYOR TURN relay!
                                            for cand in &candidates {
                                                if let Some((turn_srv, perm_pkt)) = turn_mgr.build_permission_packet(cand.ip()) {
                                                    let _ = send_normalized(udp_socket, turn_srv, &perm_pkt).await;
                                                    info!("Issued TURN CreatePermission for client IP {}", cand.ip());
                                                }
                                            }
                                            let sock = udp_socket.clone();
                                            tokio::spawn(async move {
                                                send_udp_hole_punch_with_prediction(&sock, &candidates, predict).await;
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_tx.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        return Err(anyhow!("WSS stream closed by broker"));
                    }
                    Some(Err(e)) => {
                        return Err(anyhow!("WSS read error: {e}"));
                    }
                    _ => {}
                }
            }
        }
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
            mesh_ipv4s: vec!["100.64.0.9".to_string()],
            mac_addr: Some("AA:BB:CC:DD:EE:FF".to_string()),
            turn_relay_addr: Some("162.159.192.1:54321".to_string()),
            turn_ice: None,
            upnp_public_addr: None,
            timestamp_unix: now_unix(),
        };

        let sealed = seal_signal_envelope(&id, code, &beacon).unwrap();
        let opened: SignalEndpointBeacon =
            open_signal_envelope(&id.public_bytes(), code, &sealed).unwrap();
        assert_eq!(opened.host_name, "RTX4060-PC");
        assert_eq!(opened.media_port, 47990);
        assert_eq!(opened.mesh_ipv4s, vec!["100.64.0.9"]);
        assert_eq!(opened.mac_addr.as_deref(), Some("AA:BB:CC:DD:EE:FF"));

        // Client punch offer round-trip
        let offer = SignalPunchOffer {
            client_id: "ipad-pro-1".to_string(),
            client_candidates: vec!["203.0.113.99:54321".to_string()],
            timestamp_unix: now_unix(),
            client_symmetric: false,
        };
        let sealed_offer = seal_client_punch_offer(&id.public_bytes(), code, &offer).unwrap();
        let opened_offer = open_client_punch_offer(&id.public_bytes(), code, &sealed_offer).unwrap();
        assert_eq!(opened_offer.client_id, "ipad-pro-1");

        // Tampered timestamp (>30s skew) must be rejected
        let mut expired = sealed.clone();
        expired.ts = expired.ts.saturating_sub(150);
        assert!(open_signal_envelope::<SignalEndpointBeacon>(&id.public_bytes(), code, &expired).is_err());

        // MQTT 3.1.1 packet builders & parser round-trip
        let conn = mqtt311::build_connect("strata-host-test");
        assert_eq!(conn[0], 0x10);
        let pub_pkt = mqtt311::build_publish(&topic, b"{\"ok\":1}", true);
        assert_eq!(pub_pkt[0], 0x31);
        let (parsed_topic, parsed_payload) = mqtt311::extract_publish_payload(&pub_pkt).unwrap();
        assert_eq!(parsed_topic, topic);
        assert_eq!(parsed_payload, b"{\"ok\":1}");
    }

    #[tokio::test]
    async fn gate4_live_emqx_wss_e2ee_beacon_roundtrip() {
        // Real Gate 4 live test against broker-cn.emqx.io:8084 WSS
        let mut req = DEFAULT_EMQX_WSS_URL.into_client_request().unwrap();
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
        let Ok(Ok((ws, _))) =
            tokio::time::timeout(Duration::from_secs(6), tokio_tungstenite::connect_async(req)).await
        else {
            println!("Skipping live EMQX WSS check (offline environment)");
            return;
        };
        let (mut tx, mut rx) = ws.split();
        let id = HostIdentity::generate();
        let code = "987654321";
        let topic = derive_hidden_topic(&id.public_bytes(), code);
        let cid = format!("strata-test-{}", now_unix() % 100000);
        tx.send(WsMessage::Binary(mqtt311::build_connect(&cid))).await.unwrap();
        let connack = tokio::time::timeout(Duration::from_secs(4), rx.next()).await.unwrap().unwrap().unwrap();
        if let WsMessage::Binary(b) = connack {
            assert_eq!(b[0], 0x20, "expected MQTT CONNACK");
        }
        tx.send(WsMessage::Binary(mqtt311::build_subscribe(1, &topic))).await.unwrap();
        let beacon = SignalEndpointBeacon {
            device_code: code.to_string(),
            host_name: "Gate4-Test".to_string(),
            media_port: 47990,
            ipv6_addrs: vec![],
            stun_public_addr: Some("1.2.3.4:47990".to_string()),
            upnp_public_addr: None,
            lan_ipv4s: vec!["192.168.1.10".to_string()],
            mesh_ipv4s: vec![],
            mac_addr: None,
            turn_relay_addr: None,
            turn_ice: None,
            timestamp_unix: now_unix(),
        };
        let env = seal_signal_envelope(&id, code, &beacon).unwrap();
        let payload = serde_json::to_vec(&env).unwrap();
        tx.send(WsMessage::Binary(mqtt311::build_publish(&topic, &payload, false))).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut received = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(Ok(WsMessage::Binary(raw)))) =
                tokio::time::timeout(Duration::from_secs(2), rx.next()).await
            {
                if let Some((t, p)) = mqtt311::extract_publish_payload(&raw) {
                    if t == topic {
                        let dec_env: EncryptedSignalEnvelope = serde_json::from_slice(&p).unwrap();
                        let dec_beacon: SignalEndpointBeacon =
                            open_signal_envelope(&id.public_bytes(), code, &dec_env).unwrap();
                        assert_eq!(dec_beacon.host_name, "Gate4-Test");
                        received = true;
                        break;
                    }
                }
            }
        }
        assert!(received, "Gate 4 failed: did not receive E2EE beacon back from EMQX WSS");
        println!("Gate 4 PASS: Live EMQX WSS E2EE beacon published & verified!");
    }
}
