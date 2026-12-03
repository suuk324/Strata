use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use lumadesk_net::{HostServer, HostStateStore};
use lumadesk_proto::arq::{ArqPacket, ArqStreamEngine, STREAM_CONTROL};
use lumadesk_proto::control::{
    decode_control_payload, encode_control_payload, AuthRequest, AuthResponse, ClientHello,
    ControlMsgType, ServerHello, StartStreamRequest, StreamStartedResponse,
};
use lumadesk_proto::crypto::{
    verify_handshake_signature, EphemeralKeyPair, ReplayWindow, SessionCipher, DIRECTION_C2S,
    DIRECTION_S2C,
};
use lumadesk_proto::media::{
    build_plain_udp_packet, open_udp_packet, seal_udp_packet, UdpChannel, UdpEnvelopeHeader,
    VideoShard, UDP_HEADER_LEN,
};
use lumadesk_proto::{MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};
use tokio::net::UdpSocket;

struct TestUdpClient {
    udp: UdpSocket,
    host_addr: SocketAddr,
    session_id: u32,
    cipher: SessionCipher,
    arq: ArqStreamEngine,
    c2s_ctrl_seq: u64,
    c2s_ping_seq: u64,
    s2c_ctrl_replay: ReplayWindow,
}

impl TestUdpClient {
    async fn handshake(host_addr: SocketAddr, client_id: &str) -> (Self, ServerHello) {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_kp = EphemeralKeyPair::generate();
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            min_supported_version: MIN_SUPPORTED_VERSION,
            client_id: client_id.to_string(),
            client_name: "Test iPad Pro".to_string(),
            platform: "ipad".to_string(),
            ephemeral_pubkey_b64: base64::engine::general_purpose::STANDARD
                .encode(client_kp.public),
            nonce_id: 1,
        };
        let hello_bytes = encode_control_payload(ControlMsgType::ClientHello, &hello).unwrap();
        let pkt = build_plain_udp_packet(0, UdpChannel::HandshakePlain, 1, &hello_bytes);
        udp.send_to(&pkt, host_addr).await.unwrap();

        let mut buf = vec![0u8; 65536];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut buf))
            .await
            .expect("ServerHello timeout")
            .unwrap();
        let hdr = UdpEnvelopeHeader::from_bytes(&buf[..n]).unwrap();
        assert_eq!(hdr.channel, UdpChannel::HandshakePlain);
        let (mt, body) = decode_control_payload(&buf[UDP_HEADER_LEN..n]).unwrap();
        assert_eq!(mt, ControlMsgType::ServerHello);
        let sh: ServerHello = serde_json::from_slice(body).unwrap();
        assert!(sh.compatible, "Expected compatible ServerHello");

        let server_pub: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(&sh.ephemeral_pubkey_b64)
            .unwrap()
            .try_into()
            .unwrap();
        let salt = base64::engine::general_purpose::STANDARD
            .decode(&sh.salt_b64)
            .unwrap();
        let host_id_pub: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(&sh.identity_pubkey_b64)
            .unwrap()
            .try_into()
            .unwrap();
        let sig: [u8; 64] = base64::engine::general_purpose::STANDARD
            .decode(&sh.handshake_sig_b64)
            .unwrap()
            .try_into()
            .unwrap();

        // Mandatory V5 Ed25519 handshake signature verification!
        verify_handshake_signature(&host_id_pub, &client_kp.public, &server_pub, &salt, &sig)
            .expect("Ed25519 ServerHello signature MUST verify");

        let key = client_kp.derive_session_key(&server_pub, &salt).unwrap();
        let client = Self {
            udp,
            host_addr,
            session_id: sh.session_id,
            cipher: SessionCipher::new(&key),
            arq: ArqStreamEngine::new(STREAM_CONTROL),
            c2s_ctrl_seq: 1,
            c2s_ping_seq: 1,
            s2c_ctrl_replay: ReplayWindow::new(),
        };
        (client, sh)
    }

    async fn send_control<T: serde::Serialize>(&mut self, msg_type: ControlMsgType, body: &T) {
        let payload = encode_control_payload(msg_type, body).unwrap();
        self.arq.queue_message(&payload);
        self.flush_arq().await;
    }

    async fn flush_arq(&mut self) {
        for pkt in self.arq.poll_transmit(Instant::now()) {
            let seq = self.c2s_ctrl_seq;
            self.c2s_ctrl_seq += 1;
            let sealed = seal_udp_packet(
                &self.cipher,
                DIRECTION_C2S,
                self.session_id,
                UdpChannel::ReliableControl,
                seq,
                &pkt.encode(),
            )
            .unwrap();
            self.udp.send_to(&sealed, self.host_addr).await.unwrap();
        }
    }

    async fn recv_control(&mut self) -> (ControlMsgType, Vec<u8>) {
        let mut buf = vec![0u8; 65536];
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            self.flush_arq().await;
            if let Ok(Ok((n, _))) =
                tokio::time::timeout(Duration::from_millis(200), self.udp.recv_from(&mut buf)).await
            {
                if let Ok((hdr, pt)) = open_udp_packet(&self.cipher, DIRECTION_S2C, &buf[..n]) {
                    if hdr.session_id == self.session_id && hdr.channel == UdpChannel::ReliableControl
                    {
                        assert!(self.s2c_ctrl_replay.check_and_accept(hdr.seq));
                        let arq = ArqPacket::decode(&pt).unwrap();
                        let msgs = self.arq.on_receive(arq);
                        self.flush_arq().await;
                        if let Some(first) = msgs.into_iter().next() {
                            let (mt, body) = decode_control_payload(&first).unwrap();
                            return (mt, body.to_vec());
                        }
                    }
                }
            }
        }
        panic!("Timed out waiting for ReliableControl message");
    }
}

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
        hdr10: false,
        yuv444: false,
        hardware_cursor: true,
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
