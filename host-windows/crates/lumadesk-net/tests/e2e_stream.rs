use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumadesk_net::{HostServer, HostStateStore};
use lumadesk_proto::control::{
    AuthRequest, AuthResponse, ControlMsgType, StartStreamRequest, StreamStartedResponse,
};
use lumadesk_proto::crypto::{DIRECTION_C2S, DIRECTION_S2C};
use lumadesk_proto::media::{open_udp_packet, seal_udp_packet, UdpChannel, VideoShard};
use lumadesk_proto::PROTOCOL_VERSION;

mod support;
use support::TestUdpClient;
#[tokio::test]
async fn live_desktop_2k_hevc_single_udp_e2e_and_ratelimit() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .try_init();
    let tmp = std::env::temp_dir().join(format!("lumadesk_v5_e2e_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let store = HostStateStore::load_or_create(&tmp);
    let mut st = store.state().settings;
    st.media_port = 48192;
    st.audio_enabled = false;
    store.update_settings(st);
    let pin = store.state().pin;

    let server = Arc::new(HostServer::new(store.clone()));
    let srv_bg = server.clone();
    let srv_task = tokio::spawn(async move {
        let _ = srv_bg.run().await;
    });

    tokio::time::sleep(Duration::from_millis(250)).await;
    let host_addr: SocketAddr = "127.0.0.1:48192".parse().unwrap();

    // 1. Single-UDP Handshake + Ed25519 Signature Verification + Valid PIN Auth
    let (mut client, sh) = TestUdpClient::handshake(host_addr, "ipad-v5-e2e").await;
    assert_eq!(sh.protocol_version, PROTOCOL_VERSION);

    client
        .send_control(
            ControlMsgType::AuthRequest,
            &AuthRequest {
                pin: Some(pin),
                auth_token: None,
                client_ed25519_pub_b64: None,
                relay_uses_stream: None,
            },
        )
        .await;

    let (mt, body) = client.recv_control().await;
    assert_eq!(mt, ControlMsgType::AuthResponse);
    let auth_resp: AuthResponse = serde_json::from_slice(&body).unwrap();
    assert!(auth_resp.ok, "Auth failed: {:?}", auth_resp.error);
    assert!(auth_resp.auth_token.is_some());
    assert!(!auth_resp.displays.is_empty());

    // 2. Start live 2K HEVC stream over Single-UDP
    let start_req = StartStreamRequest {
        display_index: 0,
        codec: "hevc".to_string(),
        width: 0,
        height: 0,
        fps: 60,
        bitrate_kbps: 20_000,
        audio_codec: "none".to_string(),
        fec_enabled: true,
        full_range_sdr: true,
        hdr10: Some(false),
        yuv444: Some(false),
        hardware_cursor: true,
        sdr_420_only: false,
        capture_hwnd: None,
    };
    client
        .send_control(ControlMsgType::StartStream, &start_req)
        .await;

    let (mt, body) = client.recv_control().await;
    assert_eq!(mt, ControlMsgType::StreamStarted);
    let started: StreamStartedResponse = serde_json::from_slice(&body).unwrap();
    println!("V5 Single-UDP StreamStarted: {started:?}");

    // 3. Send Single-UDP Ping right before receiving media + pong
    let ping = seal_udp_packet(
        &client.cipher,
        DIRECTION_C2S,
        client.session_id,
        UdpChannel::UdpPing,
        client.c2s_ping_seq,
        &42u64.to_le_bytes(),
    )
    .unwrap();
    client.c2s_ping_seq += 1;
    client.udp.send_to(&ping, host_addr).await.unwrap();

    // 4. Receive encrypted HEVC video shards + UDP pong on the EXACT SAME UDP socket!
    let mut video_shards = 0usize;
    let mut got_keyframe_shard = false;
    let mut got_pong = false;
    let mut buf = vec![0u8; 65536];
    let deadline = Instant::now() + Duration::from_secs(4);

    while Instant::now() < deadline && (video_shards < 10 || !got_keyframe_shard || !got_pong) {
        if let Ok(Ok((n, _))) =
            tokio::time::timeout(Duration::from_millis(400), client.udp.recv_from(&mut buf)).await
        {
            if let Ok((hdr, pt)) = open_udp_packet(&client.cipher, DIRECTION_S2C, &buf[..n]) {
                assert_eq!(hdr.session_id, client.session_id);
                match hdr.channel {
                    UdpChannel::Video => {
                        let shard = VideoShard::decode(&pt).unwrap();
                        video_shards += 1;
                        if shard.is_keyframe() {
                            got_keyframe_shard = true;
                        }
                    }
                    UdpChannel::UdpPong => {
                        got_pong = true;
                    }
                    _ => {}
                }
            }
        }
    }

    let tel = store.telemetry();
    println!(
        "V5 Single-UDP E2E verified: video_shards={video_shards}, keyframe={got_keyframe_shard}, pong={got_pong}, telemetry={tel:?}"
    );
    assert!(video_shards > 0, "expected real GPU-encoded video shards over Single-UDP");
    assert!(got_keyframe_shard, "expected at least one keyframe video shard");
    assert!(got_pong, "expected encrypted UdpPong over Single-UDP");

    // 5. Clean disconnect
    client
        .send_control(ControlMsgType::Disconnect, &serde_json::json!({}))
        .await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 6. Verify brute-force rate limiter locks after 3 wrong PINs
    let (mut attacker, _) = TestUdpClient::handshake(host_addr, "brute-forcer").await;
    let mut saw_rate_limit = false;
    for _ in 0..4 {
        attacker
            .send_control(
                ControlMsgType::AuthRequest,
                &AuthRequest {
                    pin: Some("000000".to_string()),
                    auth_token: None,
                    client_ed25519_pub_b64: None,
                    relay_uses_stream: None,
                },
            )
            .await;
        let (mt, body) = attacker.recv_control().await;
        assert_eq!(mt, ControlMsgType::AuthResponse);
        let resp: AuthResponse = serde_json::from_slice(&body).unwrap();
        assert!(!resp.ok);
        if resp.error_code.as_deref() == Some("ERR_RATE_LIMITED") {
            saw_rate_limit = true;
            assert!(resp.retry_after_s.unwrap_or(0) >= 1);
            break;
        }
    }
    assert!(saw_rate_limit, "expected ERR_RATE_LIMITED after 3 failed PIN attempts");

    srv_task.abort();
    let _ = std::fs::remove_file(&tmp);
}
