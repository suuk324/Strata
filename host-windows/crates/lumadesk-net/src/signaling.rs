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
use std::time::Duration;

use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use lumadesk_proto::crypto::random_bytes;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info, warn};

use crate::discovery::collect_host_ip_inventory;
use crate::state::HostStateStore;
use crate::stun::{send_udp_hole_punch_with_prediction, DualUdpSocket};
use crate::turn::TurnRelayManager;

pub use lumadesk_proto::signaling::*;

fn cloudflare_room_url(base: &str, hidden_topic: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(base.trim())?;
    let is_local = matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
    );
    match url.scheme() {
        "https" => {
            url.set_scheme("wss")
                .map_err(|_| anyhow!("invalid signaling URL scheme"))?;
        }
        "http" => {
            anyhow::ensure!(
                is_local,
                "signaling URL must use TLS (https:// or wss://)"
            );
            url.set_scheme("ws")
                .map_err(|_| anyhow!("invalid signaling URL scheme"))?;
        }
        "ws" | "wss" => {}
        _ => anyhow::bail!("signaling URL must use WebSocket or HTTPS"),
    }
    let room = hidden_topic.rsplit('/').next().expect("hidden topic suffix");
    url.path_segments_mut()
        .map_err(|_| anyhow!("invalid signaling room path"))?
        .pop_if_empty()
        .push(room);
    Ok(url.to_string())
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
            let cloudflare = settings.signaling_mode == "cloudflare_custom";
            let url = if cloudflare {
                settings.custom_signaling_url.trim()
            } else {
                DEFAULT_EMQX_WSS_URL
            };

            match run_signaling_session(
                url,
                cloudflare,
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

async fn run_signaling_session(
    url: &str,
    cloudflare: bool,
    store: &HostStateStore,
    udp_socket: &Arc<DualUdpSocket>,
    stun_public_addr: &Arc<Mutex<Option<String>>>,
    upnp_public_addr: &Arc<Mutex<Option<String>>>,
    nat_type: &Arc<Mutex<String>>,
    signaling_online: &Arc<AtomicBool>,
    turn_mgr: &TurnRelayManager,
) -> Result<()> {
    let st = store.state();
    let identity = store.identity();
    let hidden_topic = derive_hidden_topic(&identity.public_bytes(), &st.device_code);
    let punch_topic = format!("{hidden_topic}/punch");
    let mut req = if cloudflare {
        cloudflare_room_url(url, &hidden_topic)?.into_client_request()?
    } else {
        let mut request = url.into_client_request()?;
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("mqtt"),
        );
        request
    };
    if cloudflare {
        req.headers_mut().insert("X-Strata-Signal-Role", HeaderValue::from_static("host"));
    }

    let (ws_stream, _) =
        tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| anyhow!("WSS connect timeout"))??;

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    if !cloudflare {
        let nonce_bytes: [u8; 4] = random_bytes();
        let client_id = format!(
            "strata-host-{}-{:02x}{:02x}{:02x}{:02x}",
            &st.device_code, nonce_bytes[0], nonce_bytes[1], nonce_bytes[2], nonce_bytes[3]
        );
        ws_tx
            .send(WsMessage::Binary(mqtt311::build_connect(&client_id)))
            .await?;
        match tokio::time::timeout(Duration::from_secs(6), ws_rx.next()).await {
            Ok(Some(Ok(WsMessage::Binary(ack)))) if ack.as_slice() == [0x20, 0x02, 0, 0] => {}
            _ => return Err(anyhow!("MQTT CONNACK failed")),
        }
        ws_tx
            .send(WsMessage::Binary(mqtt311::build_subscribe(1, &punch_topic)))
            .await?;
    }

    signaling_online.store(true, Ordering::Relaxed);
    info!(
        "WAN E2EE signaling online ({url}), hidden topic={}***",
        &hidden_topic[..hidden_topic.len().min(18)]
    );

    let build_beacon_pkt = || -> Result<WsMessage> {
        let cur_st = store.state();
        let inv = collect_host_ip_inventory();
        let upnp_addr = upnp_public_addr.lock().unwrap().clone();
        let stun_addr = stun_public_addr
            .lock()
            .unwrap()
            .clone()
            .or_else(|| upnp_addr.clone());
        let (turn_relay_addr, turn_ice) = turn_mgr.advertised_allocation()
            .map(|(addr, ice)| (Some(addr), Some(ice)))
            .unwrap_or_default();
        let beacon = SignalEndpointBeacon {
            device_code: cur_st.device_code.clone(),
            host_name: cur_st.host_name.clone(),
            media_port: cur_st.settings.media_port,
            ipv6_addrs: inv.stable_ipv6s,
            stun_public_addr: stun_addr,
            lan_ipv4s: inv.lan_ipv4s,
            mesh_ipv4s: inv.mesh_ipv4s,
            mac_addr: inv.primary_mac,
            turn_relay_addr,
            turn_ice,
            upnp_public_addr: upnp_addr,
            timestamp_unix: now_unix(),
        };
        let env = seal_signal_envelope(&identity, &cur_st.device_code, &beacon)?;
        if cloudflare {
            Ok(WsMessage::Text(serde_json::to_string(&env)?))
        } else {
            let json = serde_json::to_vec(&env)?;
            Ok(WsMessage::Binary(mqtt311::build_publish(&hidden_topic, &json, true)))
        }
    };

    let mut allocation_changed = turn_mgr.watch_allocation();

    // Immediate initial retained beacon publish
    ws_tx.send(build_beacon_pkt()?).await?;

    let mut beacon_tick = tokio::time::interval(Duration::from_secs(20));
    beacon_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    beacon_tick.tick().await; // consume first immediate tick

    let mut ping_tick = tokio::time::interval(Duration::from_secs(22));
    ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping_tick.tick().await;
    let mut relay_enabled = turn_mgr.watch_enabled();

    loop {
        tokio::select! {
            _ = allocation_changed.changed() => {
                ws_tx.send(build_beacon_pkt()?).await?;
            }
            _ = relay_enabled.changed() => {
                ws_tx.send(build_beacon_pkt()?).await?;
            }
            _ = beacon_tick.tick() => {
                let current = store.state();
                if current.settings.signaling_mode == "direct_only"
                    || (current.settings.signaling_mode == "cloudflare_custom") != cloudflare
                    || (cloudflare && current.settings.custom_signaling_url.trim() != url)
                    || current.device_code != st.device_code
                {
                    signaling_online.store(false, Ordering::Relaxed);
                    return Ok(());
                }
                ws_tx.send(build_beacon_pkt()?).await?;
                debug!("Published refreshed E2EE WAN endpoint beacon");
            }
            _ = ping_tick.tick() => {
                let ping = if cloudflare {
                    WsMessage::Ping(Vec::new())
                } else {
                    WsMessage::Binary(mqtt311::build_pingreq().to_vec())
                };
                ws_tx.send(ping).await?;
            }
            msg = ws_rx.next() => {
                let envelope = match msg {
                    Some(Ok(WsMessage::Binary(raw))) if !cloudflare => {
                        mqtt311::extract_publish_payload(&raw)
                            .filter(|(topic, _)| *topic == punch_topic)
                            .and_then(|(_, payload)| serde_json::from_slice::<EncryptedSignalEnvelope>(&payload).ok())
                    }
                    Some(Ok(WsMessage::Text(raw))) if cloudflare => {
                        serde_json::from_str::<EncryptedSignalEnvelope>(&raw).ok()
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        ws_tx.send(WsMessage::Pong(p)).await?;
                        None
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        return Err(anyhow!("WSS stream closed by broker"));
                    }
                    Some(Err(e)) => return Err(anyhow!("WSS read error: {e}")),
                    _ => None,
                };
                let Some(env) = envelope else { continue };
                let cur_code = store.state().device_code;
                let Ok(offer) = open_client_punch_offer(&identity.public_bytes(), &cur_code, &env) else {
                    continue;
                };
                let candidates = parse_candidate_addrs(&offer.client_candidates);
                if candidates.is_empty() {
                    continue;
                }
                let host_nat = nat_type.lock().unwrap().clone();
                let predict = offer.client_symmetric
                    || host_nat.contains("Symmetric")
                    || host_nat.contains("未知")
                    || host_nat.contains("受限");
                info!(
                    "Received E2EE punch offer from client {} (targets={:?}, client_sym={}, predict={})",
                    offer.client_id, candidates, offer.client_symmetric, predict
                );
                if let Ok(ack_pkt) = build_beacon_pkt() {
                    let _ = ws_tx.send(ack_pkt).await;
                }
                for cand in &candidates {
                    if let Some((turn_srv, perm_pkt)) = turn_mgr.build_permission_packet(cand.ip()) {
                        let _ = turn_mgr.send_relay(udp_socket, turn_srv, &perm_pkt).await;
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

pub fn parse_candidate_addrs(strings: &[String]) -> Vec<SocketAddr> {
    strings
        .iter()
        .filter_map(|s| s.parse::<SocketAddr>().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumadesk_proto::crypto::HostIdentity;

    #[test]
    fn cloudflare_room_url_uses_the_hidden_topic_suffix() {
        let hidden = "lumadesk/v2/e19a055364c2c620a1792ab1";
        assert_eq!(
            cloudflare_room_url("wss://relay.example/", hidden).unwrap(),
            "wss://relay.example/e19a055364c2c620a1792ab1"
        );
        assert_eq!(
            cloudflare_room_url("wss://relay.example/signal/?network=test", hidden).unwrap(),
            "wss://relay.example/signal/e19a055364c2c620a1792ab1?network=test"
        );
        assert_eq!(
            cloudflare_room_url("https://relay.example", hidden).unwrap(),
            "wss://relay.example/e19a055364c2c620a1792ab1"
        );
        assert_eq!(
            cloudflare_room_url("https://relay.example/custom/", hidden).unwrap(),
            "wss://relay.example/custom/e19a055364c2c620a1792ab1"
        );
        assert_eq!(
            cloudflare_room_url("http://127.0.0.1:8787", hidden).unwrap(),
            "ws://127.0.0.1:8787/e19a055364c2c620a1792ab1"
        );
        assert_eq!(
            cloudflare_room_url("http://localhost:8787/", hidden).unwrap(),
            "ws://localhost:8787/e19a055364c2c620a1792ab1"
        );
        assert_eq!(
            cloudflare_room_url("http://[::1]:8787", hidden).unwrap(),
            "ws://[::1]:8787/e19a055364c2c620a1792ab1"
        );
        assert!(cloudflare_room_url("http://relay.example", hidden).is_err());
    }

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
