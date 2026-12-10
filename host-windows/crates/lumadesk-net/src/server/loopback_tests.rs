use super::test_udp_client::{ObservedMedia, TestUdpClient};
use super::*;
use lumadesk_proto::control::FileListResp;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use uuid::Uuid;

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("strata-loopback-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn authenticate(
    client: &mut TestUdpClient,
    pin: Option<String>,
    auth_token: Option<String>,
) -> AuthResponse {
    client
        .send_control(
            ControlMsgType::AuthRequest,
            &AuthRequest {
                pin,
                auth_token,
                client_ed25519_pub_b64: None,
                relay_uses_stream: None,
            },
        )
        .await;
    let (kind, body) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::AuthResponse);
    serde_json::from_slice(&body).unwrap()
}

fn close_datagram(client: &TestUdpClient, seq: u64) -> Vec<u8> {
    seal_udp_packet(
        &client.cipher,
        DIRECTION_C2S,
        client.session_id,
        UdpChannel::SessionClose,
        seq,
        &SESSION_CLOSE_REQUEST,
    )
    .unwrap()
}

#[tokio::test]
async fn production_controller_pairs_and_reconnects_with_the_verified_host() {
    use lumadesk_proto::client::{ClientHandshake, ClientPacket, ClientTransport};

    async fn handshake(addr: SocketAddr) -> (UdpSocket, ClientTransport) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(addr).await.unwrap();
        let attempt = ClientHandshake::new("controller-test".into(), "Strata test".into(), "windows".into()).unwrap();
        socket.send(attempt.datagram()).await.unwrap();
        let mut bytes = [0; 4096];
        let len = tokio::time::timeout(Duration::from_secs(2), socket.recv(&mut bytes))
            .await.unwrap().unwrap();
        (socket, attempt.accept(&bytes[..len]).unwrap())
    }

    async fn await_control(socket: &UdpSocket, client: &mut ClientTransport, expected: ControlMsgType) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut bytes = [0; 1536];
            loop {
                for outgoing in client.poll_control(Instant::now()).unwrap() {
                    socket.send(&outgoing).await.unwrap();
                }
                let Ok(received) = tokio::time::timeout(Duration::from_millis(30), socket.recv(&mut bytes)).await else {
                    continue;
                };
                let len = received.unwrap();
                if let Some(ClientPacket::Control(messages)) = client.receive(&bytes[..len]).unwrap() {
                    if let Some((_, payload)) = messages.into_iter().find(|(kind, _)| *kind == expected) {
                        return payload;
                    }
                }
            }
        }).await.expect("controller did not receive control response")
    }

    async fn close(socket: &UdpSocket, client: &mut ClientTransport) {
        let request = client.seal(UdpChannel::SessionClose, &SESSION_CLOSE_REQUEST).unwrap();
        socket.send(&request).await.unwrap();
        let mut bytes = [0; 1536];
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let len = socket.recv(&mut bytes).await.unwrap();
                if let Some(ClientPacket::Channel(UdpChannel::SessionClose, payload)) = client.receive(&bytes[..len]).unwrap() {
                    assert_eq!(payload, SESSION_CLOSE_CONFIRMED);
                    assert!(client.receive(&bytes[..len]).unwrap().is_none());
                    break;
                }
            }
        }).await.expect("controller did not receive close confirmation");
    }

    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::production_controller_pairs_and_reconnects_with_the_verified_host",
    ) else { return };
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.lock_on_disconnect = false;
    settings.allow_clipboard = false;
    store.update_settings(settings);
    let server = HostServer::new(store.clone());
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });
    let fingerprint = store.identity().fingerprint();

    let (socket, mut client) = handshake(addr).await;
    assert!(client.verify_fingerprint("00").is_err());
    client.verify_fingerprint(&fingerprint).unwrap();
    client.queue_control(ControlMsgType::AuthRequest, &AuthRequest {
        pin: Some(store.state().pin), auth_token: None, client_ed25519_pub_b64: None, relay_uses_stream: None,
    }).unwrap();
    let response = await_control(&socket, &mut client, ControlMsgType::AuthResponse).await;
    let paired: AuthResponse = serde_json::from_slice(&response).unwrap();
    assert!(paired.ok && paired.session_close_confirmation);
    let token = paired.auth_token.unwrap();
    close(&socket, &mut client).await;

    let reconnect_start = Instant::now();
    let (socket, mut client) = handshake(addr).await;
    client.verify_fingerprint(&fingerprint).unwrap();
    client.queue_control(ControlMsgType::AuthRequest, &AuthRequest {
        pin: None, auth_token: Some(token), client_ed25519_pub_b64: None, relay_uses_stream: None,
    }).unwrap();
    let response = await_control(&socket, &mut client, ControlMsgType::AuthResponse).await;
    let reconnected: AuthResponse = serde_json::from_slice(&response).unwrap();
    assert!(reconnected.ok && reconnected.session_id != paired.session_id);
    report_loopback_time("remembered_reconnect_ms", reconnect_start.elapsed());
    client.queue_control(ControlMsgType::Ping, &PingPong { client_ts_us: 42, server_ts_us: 0 }).unwrap();
    let pong: PingPong = serde_json::from_slice(&await_control(&socket, &mut client, ControlMsgType::Pong).await).unwrap();
    assert_eq!(pong.client_ts_us, 42);
    close(&socket, &mut client).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn production_stream_client_receives_synthetic_video_from_the_paired_host() {
    use lumadesk_proto::client::session::{CloseOutcome, ConnectionIdentity, Credential, StreamClient, StreamEvent};

    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::production_stream_client_receives_synthetic_video_from_the_paired_host",
    ) else { return };
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);

    let server = Arc::new(HostServer::new(store.clone()));
    let (paired_tx, paired_rx) = oneshot::channel();
    *server.paired_media_session.lock().unwrap() = Some(paired_tx);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        let socket = socket.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });
    let pin = store.state().pin;
    let fingerprint = store.identity().fingerprint();
    let host_identity = store.identity().public_bytes();
    let (frame, _) = synthetic_h264_keyframe(640, 360);
    let expected = frame.data.clone();
    let (connected_tx, connected_rx) = oneshot::channel();
    let client = tokio::task::spawn_blocking(move || {
        let connection_start = Instant::now();
        let mut client = StreamClient::connect(addr, ConnectionIdentity {
            client_id: "stream-controller-test", client_name: "Strata test", platform: "windows",
            host_fingerprint: &fingerprint, pinned_host_identity: Some(host_identity),
        }, Credential::Pin(&pin), || false).unwrap();
        connected_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            for event in client.poll().unwrap() {
                if let StreamEvent::Frame(received) = event {
                    assert!(received.keyframe);
                    assert_eq!(received.data, expected);
                    assert!(!client.allow_input());
                    report_loopback_time("first_encoded_frame_ms", connection_start.elapsed());
                    let close_start = Instant::now();
                    assert_eq!(client.close().unwrap(), CloseOutcome::Confirmed);
                    report_loopback_time("confirmed_close_ms", close_start.elapsed());
                    return;
                }
            }
        }
        panic!("production controller did not yield the expected video frame");
    });

    let session = tokio::time::timeout(Duration::from_secs(3), paired_rx).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(3), connected_rx).await.unwrap().unwrap();
    let start = StreamStartedResponse {
        width: 640, height: 360, fps: 30, codec: "h264".into(), audio_codec: "none".into(),
        sample_rate: 0, channels: 0, encoder_name: "isolated fixture".into(),
        full_range: true, hdr10: false, yuv444: false, native_width: 640, native_height: 360,
        first_video_frame_id: None,
        desktop_hdr_enabled: None,
        capture_hwnd: None,
    };
    let payload = encode_control_payload(ControlMsgType::StreamStarted, &start).unwrap();
    session.arq_control.lock().unwrap().queue_message(&payload);
    flush_active_arq(&session, &socket, &server.turn_mgr).await;
    let peer = session.route().peer;
    let shards = packetize_video_frame(1, frame.timestamp_us, VideoCodecId::H264, true, 0, &frame.data, true, 0.0).unwrap();
    for shard in shards.into_iter().skip(1) {
        let packet = seal_udp_packet(
            &session.cipher, DIRECTION_S2C, session.session_id, UdpChannel::Video,
            session.tx_seq.next(UdpChannel::Video), &shard.encode(),
        ).unwrap();
        send_udp_or_turn(&socket, &server.turn_mgr, peer, false, &packet).await;
    }
    client.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

async fn receive_close_confirmation(client: &TestUdpClient) -> u64 {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut buffer = [0; 1536];
        loop {
            let (size, _) = client.udp.recv_from(&mut buffer).await.unwrap();
            if let Ok((header, payload)) = open_udp_packet(&client.cipher, DIRECTION_S2C, &buffer[..size]) {
                if header.channel == UdpChannel::SessionClose {
                    assert_eq!(header.session_id, client.session_id);
                    assert_eq!(payload, SESSION_CLOSE_CONFIRMED);
                    return header.seq;
                }
            }
        }
    })
    .await
    .expect("expected authenticated close confirmation")
}

#[tokio::test]
async fn client_close_retries_and_late_receipts_leave_new_session_connected() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::client_close_retries_and_late_receipts_leave_new_session_connected",
    ) else { return };
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);

    let server = HostServer::new(store.clone());
    let (paired_tx, paired_rx) = oneshot::channel();
    *server.paired_media_session.lock().unwrap() = Some(paired_tx);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });

    let client_id = "close-confirmation-test";
    let (mut initial, _) = TestUdpClient::handshake(addr, client_id).await;
    let auth = authenticate(&mut initial, Some(store.state().pin), None).await;
    assert!(auth.ok && auth.session_close_confirmation);
    let token = auth.auth_token.unwrap();

    // Hold a teardown dependency open without involving a real terminal process.
    let session = paired_rx.await.unwrap();
    let (worker_finished, completion) = watch::channel(());
    session.closing_terminals.lock().unwrap().push(completion);
    drop(session);

    // Drop the first close request by withholding it from the loopback socket.
    let _dropped_request = close_datagram(&initial, 1);
    assert!(store.telemetry().connected);
    initial.udp.send_to(&close_datagram(&initial, 2), addr).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while store.telemetry().connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("expected the host to take the old session offline");
    assert!(tokio::time::timeout(Duration::from_millis(100), receive_close_confirmation(&initial)).await.is_err());

    drop(worker_finished);
    let request_retry = close_datagram(&initial, 3);
    initial.udp.send_to(&request_retry, addr).await.unwrap();
    // Consume the first receipt as if the network dropped it for the client.
    assert_eq!(receive_close_confirmation(&initial).await, 1);
    assert!(!store.telemetry().connected);

    let (mut replacement, _) = TestUdpClient::handshake(addr, client_id).await;
    let reauth = authenticate(&mut replacement, None, Some(token)).await;
    assert!(reauth.ok && reauth.session_close_confirmation);
    assert_ne!(reauth.session_id, auth.session_id);
    assert!(store.telemetry().connected);

    // An exact replay earns no new receipt. The old session can receive
    // repeated confirmations on fresh retries without clearing the replacement.
    initial.udp.send_to(&request_retry, addr).await.unwrap();
    initial.udp.send_to(&close_datagram(&initial, 4), addr).await.unwrap();
    assert_eq!(receive_close_confirmation(&initial).await, 2);
    initial.udp.send_to(&close_datagram(&initial, 5), addr).await.unwrap();
    assert_eq!(receive_close_confirmation(&initial).await, 3);
    assert!(tokio::time::timeout(Duration::from_millis(100), receive_close_confirmation(&initial)).await.is_err());
    assert!(store.telemetry().connected);
    let ping = PingPong { client_ts_us: now_us(), server_ts_us: 0 };
    replacement.send_control(ControlMsgType::Ping, &ping).await;
    assert_eq!(replacement.recv_control().await.0, ControlMsgType::Pong);

    replacement.udp.send_to(&close_datagram(&replacement, 1), addr).await.unwrap();
    assert_eq!(receive_close_confirmation(&replacement).await, 1);
    assert!(!store.telemetry().connected);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn total_packet_loss_still_releases_session_input() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::total_packet_loss_still_releases_session_input",
    ) else { return };
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);
    let server = HostServer::new(store.clone());
    let (release_tx, mut releases) = mpsc::unbounded_channel();
    *server.input_release_observer.lock().unwrap() = Some(release_tx);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });

    let (mut client, _) = TestUdpClient::handshake(addr, "idle-release-test").await;
    let auth = authenticate(&mut client, Some(store.state().pin), None).await;
    assert!(auth.ok);
    assert_eq!(tokio::time::timeout(Duration::from_secs(4), releases.recv()).await.unwrap(), Some(()));
    assert!(store.telemetry().connected);
    client.udp.send_to(&close_datagram(&client, 1), addr).await.unwrap();
    assert_eq!(receive_close_confirmation(&client).await, 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn microphone_status_matches_capture_generation_and_rejects_disabled_host() {
    let directory = TestDirectory::new();
    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let mut settings = store.settings();
    settings.allow_clipboard = false;
    settings.mic_passthrough = false;
    store.update_settings(settings);
    let server = HostServer::new(store.clone());
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });
    let (mut client, _) = TestUdpClient::handshake(addr, "microphone-status-test").await;
    let auth = authenticate(&mut client, Some(store.state().pin), None).await;
    assert!(auth.ok && auth.mic_uplink_status);

    let audio = AudioPacket {
        frame_id: 1, timestamp_us: now_us(), codec: AudioCodecId::PcmS16Le,
        channels: 1, sample_rate: 48_000, sample_count: 480, data: vec![0; 960],
    }.encode();
    let frame = |generation: u32, seq| {
        let mut payload = generation.to_le_bytes().to_vec();
        payload.extend_from_slice(&audio);
        seal_udp_packet(&client.cipher, DIRECTION_C2S, auth.session_id, UdpChannel::Microphone, seq, &payload).unwrap()
    };
    let disabled = frame(1, 1);
    let duplicate = frame(1, 2);
    let obsolete = frame(2, 3);
    let current = frame(3, 4);

    client.udp.send_to(&disabled, addr).await.unwrap();
    client.udp.send_to(&duplicate, addr).await.unwrap();
    let (kind, payload) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::MicUplinkStatus);
    let status: MicUplinkStatus = serde_json::from_slice(&payload).unwrap();
    assert_eq!((status.generation, status.state), (1, MicReceiverState::Disabled));

    client.send_control(ControlMsgType::MicUplinkStop, &MicUplinkStop { generation: 2 }).await;
    let ping = PingPong { client_ts_us: now_us(), server_ts_us: 0 };
    client.send_control(ControlMsgType::Ping, &ping).await;
    assert_eq!(client.recv_control().await.0, ControlMsgType::Pong);
    client.udp.send_to(&obsolete, addr).await.unwrap();
    client.udp.send_to(&current, addr).await.unwrap();
    let (kind, payload) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::MicUplinkStatus);
    let status: MicUplinkStatus = serde_json::from_slice(&payload).unwrap();
    assert_eq!((status.generation, status.state), (3, MicReceiverState::Disabled));
    assert!(store.telemetry().connected);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn terminal_status_and_permission_revocation_keep_control_responsive() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::terminal_status_and_permission_revocation_keep_control_responsive",
    ) else { return };
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).with_test_writer().try_init();
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);

    let server = Arc::new(HostServer::new(store.clone()));
    let (paired_tx, paired_rx) = oneshot::channel();
    *server.paired_media_session.lock().unwrap() = Some(paired_tx);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });

    let (mut client, _) = TestUdpClient::handshake(addr, "terminal-permission-test").await;
    let auth = authenticate(&mut client, Some(store.state().pin), None).await;
    assert!(auth.ok && auth.terminal_status);
    let session = paired_rx.await.unwrap();
    let set_permission = |enabled| {
        let patch = serde_json::json!({"allow_terminal": enabled});
        store.save_settings_patch(patch.as_object().unwrap().clone()).unwrap();
    };
    let open = |term_id| TerminalOpenMsg { term_id, cols: 80, rows: 24, shell: Some("powershell".into()) };

    client.send_terminal(ControlMsgType::TerminalOpen, &open(1)).await;
    let (kind, payload) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::TerminalStatus);
    let rejected: TerminalStatusMsg = serde_json::from_slice(&payload).unwrap();
    assert_eq!((rejected.term_id, rejected.state), (1, TerminalStatusKind::Rejected));
    assert!(session.terminals.lock().unwrap().is_empty());

    set_permission(true);
    client.send_terminal(ControlMsgType::TerminalOpen, &open(2)).await;
    let (kind, payload) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::TerminalStatus);
    let ready: TerminalStatusMsg = serde_json::from_slice(&payload).unwrap();
    assert_eq!((ready.term_id, ready.state), (2, TerminalStatusKind::Ready));
    let mut completion = session.terminals.lock().unwrap().get(&2).unwrap().completion.clone();

    // Separate the marker in the command so echoing input cannot pass for
    // actual command output. The test revokes permission during a benign wait.
    let input = TerminalDataMsg {
        term_id: 2,
        data_b64: base64::engine::general_purpose::STANDARD.encode(
            b"Write-Output ('STRATA_TEST_' + 'READY'); Start-Sleep -Seconds 10\r\n",
        ),
    };
    client.send_terminal(ControlMsgType::TerminalData, &input).await;
    let mut output = Vec::new();
    let marker = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let (kind, payload) = client.recv_terminal().await;
            assert_eq!(kind, ControlMsgType::TerminalData);
            let data: TerminalDataMsg = serde_json::from_slice(&payload).unwrap();
            assert_eq!(data.term_id, 2);
            output.extend(base64::engine::general_purpose::STANDARD.decode(data.data_b64).unwrap());
            if output.windows(b"STRATA_TEST_READY".len()).any(|window| window == b"STRATA_TEST_READY") {
                break;
            }
        }
    }).await;
    assert!(marker.is_ok(), "test shell did not start its benign wait, output: {:?}", String::from_utf8_lossy(&output));
    // An immediate re-enable must not restore the old terminal.
    set_permission(false);
    set_permission(true);
    server.notify_host_state_changed();
    let (kind, payload) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::TerminalStatus);
    let closed: TerminalStatusMsg = serde_json::from_slice(&payload).unwrap();
    assert_eq!((closed.term_id, closed.state), (2, TerminalStatusKind::Closed));
    assert!(session.terminals.lock().unwrap().is_empty());

    let ping = PingPong { client_ts_us: now_us(), server_ts_us: 0 };
    client.send_control(ControlMsgType::Ping, &ping).await;
    let (kind, _) = tokio::time::timeout(Duration::from_secs(1), client.recv_control()).await.unwrap();
    assert_eq!(kind, ControlMsgType::Pong);
    assert!(tokio::time::timeout(Duration::from_secs(3), completion.changed()).await.unwrap().is_err());
    assert!(store.telemetry().connected);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn host_state_sync_reports_authorized_settings_and_live_changes() {
    let directory = TestDirectory::new();
    let store = HostStateStore::load_or_create(&directory.0.join("host_config.json"));
    let mut settings = store.settings();
    settings.allow_input_control = true;
    settings.allow_clipboard = false;
    settings.audio_enabled = true;
    settings.privacy_mode = "off".into();
    store.update_settings(settings);

    let server = Arc::new(HostServer::new(store.clone()));
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });

    let (mut client, _) = TestUdpClient::handshake_with_host_state(addr, "host-state-test", true).await;
    let auth = authenticate(&mut client, Some(store.state().pin), None).await;
    assert!(auth.ok);
    let (kind, bytes) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::HostStateSync);
    let initial: HostStateSync = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(initial.privacy_mode, "off");
    assert!(initial.allow_input_control && initial.audio_enabled);

    let patch = serde_json::json!({"allow_input_control": false, "audio_enabled": false});
    store.save_settings_patch(patch.as_object().unwrap().clone()).unwrap();
    server.notify_host_state_changed();
    let (kind, bytes) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::HostStateSync);
    let changed: HostStateSync = serde_json::from_slice(&bytes).unwrap();
    assert!(!changed.allow_input_control && !changed.audio_enabled);
    assert_eq!(changed.privacy_mode, initial.privacy_mode);

    task.abort();
    let _ = task.await;
}

async fn start_upload(client: &mut TestUdpClient, id: &str, name: &str, size: u64) {
    client
        .send_file(
            ControlMsgType::FileUploadInit,
            &FileUploadInit {
                transfer_id: id.into(),
                file_name: name.into(),
                target_dir: None,
                total_size: size,
                offset: 0,
            },
        )
        .await;
}

async fn send_chunk(client: &mut TestUdpClient, id: &str, offset: u64, bytes: &[u8]) {
    client
        .send_file(
            ControlMsgType::FileChunk,
            &FileChunkMsg {
                transfer_id: id.into(),
                offset,
                data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        )
        .await;
}

async fn read_file_completion(client: &mut TestUdpClient) -> FileCompleteMsg {
    let (kind, body) = client.recv_file().await;
    assert_eq!(kind, ControlMsgType::FileComplete);
    serde_json::from_slice(&body).unwrap()
}

async fn read_completion(client: &mut TestUdpClient, id: &str) -> FileCompleteMsg {
    let done = read_file_completion(client).await;
    assert_eq!(done.transfer_id, id);
    done
}

#[tokio::test]
async fn disconnect_confirmation_from_live_idle_host() {
    let directory = TestDirectory::new();
    let server = Arc::new(HostServer::new(HostStateStore::load_or_create(directory.0.join("host.json"))));
    let socket = crate::stun::DualUdpSocket::from_v4(Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });
    tokio::task::yield_now().await;
    let result = tokio::task::spawn_blocking(move || server.disconnect_and_confirm(Duration::from_secs(1)))
        .await.unwrap();
    assert_eq!(result, Ok(()));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn connectivity_self_test_rejects_cached_results_when_network_is_unavailable() {
    let directory = TestDirectory::new();
    let server = HostServer::new(HostStateStore::load_or_create(directory.0.join("host.json")));
    *server.stun_public_addr.lock().unwrap() = Some("192.0.2.1:47990".into());

    assert_eq!(
        server.connectivity_self_test_snapshot().await,
        Err(ConnectivitySelfTestError::NetworkUnavailable)
    );
}

#[tokio::test]
async fn connectivity_self_test_reports_a_fresh_mapping_as_unverified() {
    let directory = TestDirectory::new();
    let server = Arc::new(HostServer::new(HostStateStore::load_or_create(
        directory.0.join("host.json"),
    )));
    let socket = DualUdpSocket::from_v4(Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
    *server.udp_socket_ref.lock().unwrap() = Some(socket);
    let worker = tokio::spawn({
        let server = server.clone();
        async move {
            server.stun_wake.notified().await;
            *server.stun_public_addr.lock().unwrap() = Some("192.0.2.42:47990".into());
            server.stun_reply_count.store(2, Ordering::Relaxed);
            server.stun_gen.fetch_add(1, Ordering::Release);
        }
    });
    let report = server.connectivity_self_test_snapshot().await.unwrap();
    worker.await.unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["stun_public_addr"], "192.0.2.42:47990");
    assert_eq!(report["stun_reply_count"], 2);
    assert_eq!(report["wan_verification"], "unverified");
}

#[tokio::test]
async fn connectivity_self_test_reports_probe_timeout_without_new_results() {
    let directory = TestDirectory::new();
    let server = HostServer::new(HostStateStore::load_or_create(directory.0.join("host.json")));
    let socket = DualUdpSocket::from_v4(Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
    *server.udp_socket_ref.lock().unwrap() = Some(socket);
    let result = tokio::time::timeout(
        Duration::from_secs(6),
        server.connectivity_self_test_snapshot(),
    )
    .await
    .expect("self-test must return its own timeout");
    assert_eq!(result, Err(ConnectivitySelfTestError::ProbeTimedOut));
}

#[test]
fn disconnect_confirmation_requires_a_host_reply() {
    let directory = TestDirectory::new();
    let server = HostServer::new(HostStateStore::load_or_create(directory.0.join("host.json")));
    assert_eq!(server.disconnect_and_confirm(Duration::from_millis(20)), Err(DisconnectError::Unavailable));
    let (tx, mut receiver) = mpsc::channel(1);
    *server.session_command_tx.lock().unwrap() = Some(tx);
    assert_eq!(server.disconnect_and_confirm(Duration::from_millis(20)), Err(DisconnectError::TimedOut));
    let SessionCommand::Disconnect(request) = receiver.try_recv().unwrap() else {
        panic!("expected disconnect request")
    };
    let (deadline, reply) = request.confirmation.unwrap();
    assert!(Instant::now() >= deadline);
    assert!(reply.send(()).is_err());
}

#[test]
fn revoke_keeps_trust_when_persistence_fails() {
    let directory = TestDirectory::new();
    let config = directory.0.join("host.json");
    let store = HostStateStore::load_or_create(&config);
    let token = store.register_paired_device("phone".into(), "Test phone".into(), "ipad".into());
    let server = HostServer::new(store.clone());
    std::fs::rename(&config, directory.0.join("confirmed.json")).unwrap();
    std::fs::create_dir(&config).unwrap();

    assert!(matches!(
        server.revoke_device_and_confirm("phone", Duration::from_secs(1)),
        Err(RevokeDeviceError::SaveFailed(_))
    ));
    assert!(store.verify_token("phone", &token));
}

#[test]
fn revoke_without_runtime_confirmation_reports_timeout() {
    let directory = TestDirectory::new();
    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let token = store.register_paired_device("phone".into(), "Test phone".into(), "ipad".into());
    let server = HostServer::new(store.clone());
    let (tx, mut receiver) = mpsc::channel(1);
    *server.session_command_tx.lock().unwrap() = Some(tx);
    assert!(matches!(
        server.revoke_device_and_confirm("phone", Duration::from_millis(20)),
        Err(RevokeDeviceError::TimedOut)
    ));
    let SessionCommand::Revoke { deadline, .. } = receiver.try_recv().unwrap() else {
        panic!("expected revoke request")
    };
    assert!(Instant::now() >= deadline);
    assert!(store.verify_token("phone", &token));
}

fn isolated_session_test_profile(test: &str) -> Option<PathBuf> {
    // Session cleanup consults the audio backup under APPDATA. The child
    // process has its own profile so the running host's recovery file is never read.
    const FIXTURE_PROFILE: &str = "STRATA_ISOLATED_SESSION_TEST_PROFILE";
    let Some(profile) = std::env::var_os(FIXTURE_PROFILE) else {
        let directory = TestDirectory::new();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test, "--test-threads=1"])
            .env(FIXTURE_PROFILE, &directory.0)
            .env("APPDATA", &directory.0);
        let timings = std::env::var_os("STRATA_LOOPBACK_TIMINGS").is_some();
        if timings {
            command.arg("--nocapture");
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if timings {
            for line in stdout.lines().filter(|line| line.contains("strata_timing,")) {
                println!("{}", &line[line.find("strata_timing,").unwrap()..]);
            }
        }
        return None;
    };
    assert_eq!(std::env::var_os("APPDATA").as_ref(), Some(&profile));
    let profile = PathBuf::from(profile);
    assert!(!profile.join("Strata/saved_audio_device.txt").exists());
    Some(profile)
}

fn report_loopback_time(metric: &str, elapsed: Duration) {
    if std::env::var_os("STRATA_LOOPBACK_TIMINGS").is_some() {
        println!("strata_timing,{metric},{:.3}", elapsed.as_secs_f64() * 1_000.0);
    }
}

#[tokio::test]
async fn revoke_ends_only_the_target_pairing_and_session() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::revoke_ends_only_the_target_pairing_and_session",
    ) else {
        return;
    };
    let config = profile.join("host.json");
    let store = HostStateStore::load_or_create(&config);
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);
    let pin = store.state().pin;
    let inactive = store.register_paired_device("inactive".into(), "Inactive test phone".into(), "ipad".into());
    let other = store.register_paired_device("other".into(), "Other test phone".into(), "ipad".into());

    let server = Arc::new(HostServer::new(store.clone()));
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });
    let (mut client, _) = TestUdpClient::handshake(addr, "active").await;
    let token = authenticate(&mut client, Some(pin), None).await.auth_token.unwrap();

    let revoke = |client_id: &'static str| {
        let server = server.clone();
        tokio::task::spawn_blocking(move || {
            server.revoke_device_and_confirm(client_id, Duration::from_secs(4))
        })
    };
    revoke("inactive").await.unwrap().unwrap();
    assert!(store.telemetry().connected);
    assert!(store.verify_token("active", &token));
    assert!(!store.verify_token("inactive", &inactive));

    revoke("active").await.unwrap().unwrap();
    let (kind, _) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::Disconnect);
    assert!(!store.telemetry().connected);
    assert!(!store.verify_token("active", &token));

    let (mut reconnect, _) = TestUdpClient::handshake(addr, "active").await;
    assert!(!authenticate(&mut reconnect, None, Some(token)).await.ok);
    let (mut unaffected, _) = TestUdpClient::handshake(addr, "other").await;
    assert!(authenticate(&mut unaffected, None, Some(other.clone())).await.ok);
    revoke("active").await.unwrap().unwrap();
    assert!(store.telemetry().connected);
    let persisted: crate::state::PersistedHostState =
        serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(persisted.paired_devices.len(), 1);
    assert_eq!(persisted.paired_devices[0].client_id, "other");
    assert!(store.verify_token("other", &other));

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn local_disconnect_allows_the_same_paired_device_to_reconnect() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::local_disconnect_allows_the_same_paired_device_to_reconnect",
    ) else {
        return;
    };
    let store = HostStateStore::load_or_create(&profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);
    let pin = store.state().pin;

    let server = Arc::new(HostServer::new(store.clone()));
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn({
        let server = server.clone();
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await }
    });

    const CLIENT_ID: &str = "reconnect-test";
    let (mut initial, _) = TestUdpClient::handshake(addr, CLIENT_ID).await;
    let auth = authenticate(&mut initial, Some(pin), None).await;
    assert!(auth.ok);
    let token = auth.auth_token.unwrap();
    assert!(store.telemetry().connected);

    let disconnect = || {
        let server = server.clone();
        tokio::task::spawn_blocking(move || server.disconnect_and_confirm(Duration::from_secs(4)))
    };
    assert_eq!(disconnect().await.unwrap(), Ok(()));
    assert!(!store.telemetry().connected);
    assert_eq!(initial.recv_control().await.0, ControlMsgType::Disconnect);
    assert!(store.verify_token(CLIENT_ID, &token));

    let (mut reconnected, _) = TestUdpClient::handshake(addr, CLIENT_ID).await;
    let reauth = authenticate(&mut reconnected, None, Some(token)).await;
    assert!(reauth.ok);
    assert_ne!(auth.session_id, reauth.session_id);
    assert!(store.telemetry().connected);

    let ping = PingPong {
        client_ts_us: now_us(),
        server_ts_us: 0,
    };
    reconnected.send_control(ControlMsgType::Ping, &ping).await;
    let (kind, body) = reconnected.recv_control().await;
    assert_eq!(kind, ControlMsgType::Pong);
    let pong: PingPong = serde_json::from_slice(&body).unwrap();
    assert_eq!(pong.client_ts_us, ping.client_ts_us);
    assert_ne!(pong.server_ts_us, 0);

    assert_eq!(disconnect().await.unwrap(), Ok(()));
    assert!(!store.telemetry().connected);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn relay_reconnect_replaces_the_direct_session_status() {
    exercise_relay_route("server::loopback_tests::relay_reconnect_replaces_the_direct_session_status", false).await;
}

#[tokio::test]
async fn authenticated_relay_session_upgrades_to_direct_without_resetting_arq() {
    exercise_relay_route("server::loopback_tests::authenticated_relay_session_upgrades_to_direct_without_resetting_arq", true).await;
}

async fn exercise_relay_route(test: &str, hot_upgrade: bool) {
    use crate::turn::{wrap_channel_data, TurnIceCredentials};

    let Some(profile) = isolated_session_test_profile(test) else {
        return;
    };
    let store = HostStateStore::load_or_create(&profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    settings.turn_mode = "custom".into();
    store.update_settings(settings);
    let pin = store.state().pin;

    let server = HostServer::new(store.clone());
    let host = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let host_addr = host.local_addr().unwrap();
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let channel = 0x4000;
    server.turn_mgr.install_allocation(
        relay_addr,
        relay_addr,
        TurnIceCredentials {
            turn_url: format!("turn:{relay_addr}"),
            username: "loopback-fixture".into(),
            credential: "loopback-fixture".into(),
        },
        "loopback-fixture".into(),
        "loopback-fixture".into(),
        [0; 16],
        600,
    );
    assert!(server.turn_mgr.register_relayed_peer(relay_addr).is_some());
    server.turn_mgr.mark_all_channels_bound();
    let relay_manager = server.turn_mgr.clone();
    assert_eq!(server.turn_mgr.lookup_channel_peer(channel), Some(relay_addr));

    let socket = DualUdpSocket::from_v4(host);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });
    let relay_task = tokio::spawn(async move {
        let mut buffer = vec![0; 65_536];
        let mut client_addr = None;
        loop {
            let (len, peer) = relay.recv_from(&mut buffer).await.unwrap();
            if peer == host_addr {
                let (received_channel, inner) = parse_channel_data(&buffer[..len]).unwrap();
                assert_eq!(received_channel, channel);
                relay.send_to(inner, client_addr.unwrap()).await.unwrap();
            } else if *client_addr.get_or_insert(peer) == peer {
                let wrapped = wrap_channel_data(channel, &buffer[..len]);
                relay.send_to(&wrapped, host_addr).await.unwrap();
            }
        }
    });

    const CLIENT_ID: &str = "route-reconnect-test";
    let (mut direct, _) = TestUdpClient::handshake(host_addr, CLIENT_ID).await;
    let auth = authenticate(&mut direct, Some(pin), None).await;
    assert!(auth.ok);
    let token = auth.auth_token.unwrap();
    assert!(store.telemetry().connected);
    assert_eq!(store.telemetry().transport, Some(SessionTransport::Direct));

    let (mut relayed, _) = TestUdpClient::handshake(relay_addr, CLIENT_ID).await;
    let auth = authenticate(&mut relayed, None, Some(token.clone())).await;
    assert!(auth.ok);
    assert_eq!(direct.recv_control().await.0, ControlMsgType::Disconnect);

    let ping = PingPong {
        client_ts_us: now_us(),
        server_ts_us: 0,
    };
    relayed.send_control(ControlMsgType::Ping, &ping).await;
    let (kind, body) = relayed.recv_control().await;
    assert_eq!(kind, ControlMsgType::Pong);
    let pong: PingPong = serde_json::from_slice(&body).unwrap();
    assert_eq!(pong.client_ts_us, ping.client_ts_us);
    let relayed_status = store.telemetry();
    assert!(relayed_status.connected, "relayed session responds, but status shows idle");
    assert_eq!(relayed_status.transport, Some(SessionTransport::Relay));

    if hot_upgrade {
        let candidate = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let token = [0x12; 8];
        let mut probe = [0; 13];
        probe[..4].copy_from_slice(DIRECT_PROBE_MAGIC);
        probe[5..].copy_from_slice(&token);
        let mut commit = probe;
        commit[4] = 1;
        let encode = |seq, body: &[u8]| {
            seal_udp_packet(&relayed.cipher, DIRECTION_C2S, relayed.session_id,
                UdpChannel::UdpPing, seq, body).unwrap()
        };
        let mut buffer = [0; 2048];

        let mut invalid = encode(1, &probe);
        *invalid.last_mut().unwrap() ^= 1;
        candidate.send_to(&invalid, host_addr).await.unwrap();
        candidate.send_to(&encode(2, &commit), host_addr).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(80), candidate.recv_from(&mut buffer)).await.is_err());
        assert_eq!(store.telemetry().transport, Some(SessionTransport::Relay));

        async fn expect_pong(sock: &UdpSocket, host: SocketAddr, client: &TestUdpClient, expected: &[u8]) {
            let mut data = [0; 2048];
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let (n, src) = sock.recv_from(&mut data).await.unwrap();
                    assert_eq!(src, host);
                    let (header, body) = open_udp_packet(&client.cipher, DIRECTION_S2C, &data[..n]).unwrap();
                    assert_eq!(header.session_id, client.session_id);
                    if header.channel == UdpChannel::UdpPong {
                        assert_eq!(body, expected);
                        return;
                    }
                }
            }).await.expect("direct Pong timed out");
        }
        let probe_packet = encode(3, &probe);
        let wrong_address = encode(4, &commit);
        let commit_packet = encode(5, &commit);
        let commit_retry_packet = encode(6, &commit);
        candidate.send_to(&probe_packet, host_addr).await.unwrap();
        expect_pong(&candidate, host_addr, &relayed, &probe).await;
        other.send_to(&wrong_address, host_addr).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(80), other.recv_from(&mut buffer)).await.is_err());
        relayed.send_control(ControlMsgType::Ping, &ping).await;
        assert_eq!(relayed.recv_control().await.0, ControlMsgType::Pong);
        assert_eq!(store.telemetry().transport, Some(SessionTransport::Relay));

        candidate.send_to(&commit_packet, host_addr).await.unwrap();
        expect_pong(&candidate, host_addr, &relayed, &commit).await;
        candidate.send_to(&commit_retry_packet, host_addr).await.unwrap();
        expect_pong(&candidate, host_addr, &relayed, &commit).await;
        assert_eq!(store.telemetry().transport, Some(SessionTransport::Direct));

        let session_id = relayed.session_id;
        relayed.switch_route(candidate, host_addr);
        relay_manager.set_enabled(false);
        relayed.send_control(ControlMsgType::Ping, &ping).await;
        assert_eq!(relayed.recv_control().await.0, ControlMsgType::Pong);
        assert_eq!(relayed.session_id, session_id);
        assert!(store.telemetry().connected);
    } else {
        relay_manager.set_enabled(false);
        tokio::time::timeout(Duration::from_secs(1), async {
            while store.telemetry().connected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("relay disable did not close the relayed session");
        assert_eq!(store.telemetry().transport, None);

        let (mut resumed, _) = TestUdpClient::handshake(host_addr, CLIENT_ID).await;
        assert!(authenticate(&mut resumed, None, Some(token)).await.ok);
        assert_eq!(store.telemetry().transport, Some(SessionTransport::Direct));
    }

    relay_task.abort();
    assert!(relay_task.await.unwrap_err().is_cancelled());
    host_task.abort();
    assert!(host_task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn graceful_exit_waits_for_upload_cleanup_and_preserves_pairing() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::graceful_exit_waits_for_upload_cleanup_and_preserves_pairing",
    ) else {
        return;
    };
    let config = profile.join("host.json");
    let files = profile.join("files");
    let store = HostStateStore::load_or_create(&config);
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_file_transfer = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    settings.file_save_dir = files.to_string_lossy().into_owned();
    store.update_settings(settings);

    let start_host = |server: Arc<HostServer>| async move {
        let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = udp.local_addr().unwrap();
        let socket = DualUdpSocket::from_v4(udp);
        let (stun_tx, _stun_rx) = mpsc::channel(1);
        let (turn_tx, _turn_rx) = mpsc::channel(1);
        let work = tokio::spawn(async move {
            server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
        });
        (addr, work)
    };

    const CLIENT_ID: &str = "exit-file-test";
    const NAME: &str = "断开重传.txt";
    let server = Arc::new(HostServer::new(store.clone()));
    let (addr, host_task) = start_host(server.clone()).await;
    let (mut client, _) = TestUdpClient::handshake(addr, CLIENT_ID).await;
    let auth = authenticate(&mut client, Some(store.state().pin), None).await;
    assert!(auth.ok);
    let token = auth.auth_token.unwrap();

    let part = vec![7u8; 4 * 1024];
    let total = part.len() as u64 * 2;
    start_upload(&mut client, "unfinished", NAME, total).await;
    send_chunk(&mut client, "unfinished", 0, &part).await;
    client.wait_for_file_ack().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if files.read_dir().into_iter().flatten().flatten().any(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "part")
                    && std::fs::read(entry.path()).is_ok_and(|bytes| bytes == part)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("unfinished upload was not written");
    assert!(!files.join(NAME).exists());

    let (finished, done) = std::sync::mpsc::channel();
    let shutting_down = server.clone();
    let shutdown = std::thread::spawn(move || {
        shutting_down.graceful_shutdown();
        finished.send(()).unwrap();
    });

    // The current-thread runtime cannot service cleanup during this wait.
    assert_eq!(
        done.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "graceful shutdown returned before the active session could clean up"
    );
    tokio::task::spawn_blocking(move || {
        done.recv_timeout(Duration::from_secs(6)).unwrap();
        shutdown.join().unwrap();
    })
    .await
    .unwrap();

    assert!(!store.telemetry().connected);
    assert_eq!(client.recv_control().await.0, ControlMsgType::Disconnect);
    assert_eq!(files.read_dir().unwrap().count(), 0);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(200),
            TestUdpClient::handshake(addr, CLIENT_ID),
        )
        .await
        .is_err(),
        "host accepted a new handshake while exiting"
    );
    host_task.abort();
    assert!(host_task.await.unwrap_err().is_cancelled());

    let reopened = HostStateStore::load_or_create(&config);
    let (addr, host_task) = start_host(Arc::new(HostServer::new(reopened))).await;
    let (mut reconnect, _) = TestUdpClient::handshake(addr, CLIENT_ID).await;
    assert!(authenticate(&mut reconnect, None, Some(token)).await.ok);

    let contents = b"retransmitted after restart";
    let digest = hex::encode(Sha256::digest(contents));
    start_upload(&mut reconnect, "retry", NAME, contents.len() as u64).await;
    send_chunk(&mut reconnect, "retry", 0, contents).await;
    reconnect
        .send_file(
            ControlMsgType::FileComplete,
            &FileCompleteMsg {
                transfer_id: "retry".into(),
                total_size: contents.len() as u64,
                sha256_hex: digest.clone(),
                ok: true,
                error: None,
            },
        )
        .await;
    let response = read_completion(&mut reconnect, "retry").await;
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.sha256_hex, digest);
    assert_eq!(std::fs::read(files.join(NAME)).unwrap(), contents);
    assert_eq!(files.read_dir().unwrap().count(), 1);

    host_task.abort();
    assert!(host_task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn disabling_control_releases_session_input_during_an_active_connection() {
    let Some(profile) = isolated_session_test_profile(
        "server::loopback_tests::disabling_control_releases_session_input_during_an_active_connection",
    ) else {
        return;
    };
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_input_control = true;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);

    let server = HostServer::new(store.clone());
    let (observe_release, mut releases) = mpsc::unbounded_channel();
    *server.input_release_observer.lock().unwrap() = Some(observe_release);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1).await
    });

    let (mut client, _) = TestUdpClient::handshake(addr, "input-toggle-test").await;
    assert!(authenticate(&mut client, Some(store.state().pin), None).await.ok);
    let set_input_control = |allowed| {
        store
            .save_settings_patch(serde_json::Map::from_iter([(
                "allow_input_control".into(),
                serde_json::Value::Bool(allowed),
            )]))
            .unwrap();
    };
    let initial_epoch = store.input_epoch_if_allowed().unwrap();
    set_input_control(false);
    assert_eq!(store.input_epoch_if_allowed(), None);
    let ping = PingPong {
        client_ts_us: now_us(),
        server_ts_us: 0,
    };
    client.send_control(ControlMsgType::Ping, &ping).await;
    assert_eq!(client.recv_control().await.0, ControlMsgType::Pong);
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(600), releases.recv()).await,
        Ok(Some(())),
        "the connected input worker did not release its input after permission was disabled"
    );
    assert!(store.telemetry().connected);

    set_input_control(true);
    let reenabled_epoch = store.input_epoch_if_allowed().unwrap();
    assert_ne!(initial_epoch, reenabled_epoch);
    set_input_control(false);
    set_input_control(true);
    assert_ne!(store.input_epoch_if_allowed(), Some(reenabled_epoch));
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(600), releases.recv()).await,
        Ok(Some(())),
        "a quick disable and re-enable lost the release"
    );
    assert!(store.settings().allow_input_control);
    assert!(store.telemetry().connected);

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[test]
fn settings_patch_commits_before_publishing_and_preserves_other_fields() {
    let directory = TestDirectory::new();
    let config = directory.0.join("host.json");
    let store = HostStateStore::load_or_create(&config);
    let original = store.settings();
    let patch = |value| serde_json::Map::from_iter([("minimize_to_tray".into(), value)]);
    store.save_settings_patch(patch(serde_json::json!(!original.minimize_to_tray))).unwrap();
    let persisted: crate::state::PersistedHostState =
        serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(persisted.settings.minimize_to_tray, !original.minimize_to_tray);
    assert_eq!(persisted.settings.allow_input_control, original.allow_input_control);

    let saved = directory.0.join("confirmed.json");
    std::fs::rename(&config, &saved).unwrap();
    std::fs::create_dir(&config).unwrap();
    assert!(store.save_settings_patch(patch(serde_json::json!(original.minimize_to_tray))).is_err());
    assert_eq!(store.settings().minimize_to_tray, !original.minimize_to_tray);
    assert!(store.save_settings_patch(patch(serde_json::json!("wrong type"))).is_err());
    let epoch = store.input_epoch_if_allowed().unwrap();
    let revocations = store.watch_input_revocations();
    let deny_control = serde_json::Map::from_iter([("allow_input_control".into(), serde_json::Value::Bool(false))]);
    assert!(store.save_settings_patch(deny_control).is_err());
    assert_eq!(store.input_epoch_if_allowed(), Some(epoch));
    assert!(!revocations.has_changed().unwrap());
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 2);
}

#[test]
fn disabling_turn_persists_and_preserves_saved_credentials() {
    let directory = TestDirectory::new();
    let config = directory.0.join("host.json");
    let store = HostStateStore::load_or_create(&config);
    store.save_turn_config(serde_json::from_value(serde_json::json!({
        "turn_mode": "cloudflare", "cf_turn_key_id": "fixture-key", "cf_api_token": "fixture-secret",
    })).unwrap()).unwrap();
    assert_ne!(store.settings().cf_turn_api_token_dpapi_b64, "fixture-secret");
    let disable = || serde_json::from_value(serde_json::json!({
        "turn_mode": "off", "cf_turn_key_id": "unsaved-edit", "cf_api_token": "unsaved-secret",
    })).unwrap();
    let old_config = directory.0.join("saved.json");
    std::fs::rename(&config, &old_config).unwrap();
    std::fs::create_dir(&config).unwrap();
    assert!(store.save_turn_config(disable()).is_err());
    assert_eq!(store.settings().turn_mode, "cloudflare");
    std::fs::remove_dir(&config).unwrap();
    std::fs::rename(&old_config, &config).unwrap();
    let encrypted = store.settings().cf_turn_api_token_dpapi_b64;
    store.save_turn_config(disable()).unwrap();
    let saved = HostStateStore::load_or_create(&config).settings();
    assert_eq!(saved.turn_mode, "off");
    assert_eq!(saved.cf_turn_key_id, "fixture-key");
    assert_eq!(saved.cf_turn_api_token_dpapi_b64, encrypted);
}

#[test]
fn direct_datagrams_remain_direct_and_disabled_relay_cannot_forward() {
    let relay = TurnRelayManager::new();
    let server = "127.0.0.1:3478".parse().unwrap();
    let relayed = "127.0.0.1:54400".parse().unwrap();
    let peer = "127.0.0.1:55000".parse().unwrap();
    relay.install_allocation(server, relayed, crate::turn::TurnIceCredentials {
        turn_url: "turn:127.0.0.1:3478".into(), username: "fixture".into(), credential: "fixture".into(),
    }, "fixture".into(), "fixture".into(), [0; 16], 600);
    relay.register_relayed_peer(peer).unwrap();
    let (direct, packet) = peer_datagram(&relay, peer, false, b"hello").unwrap();
    assert_eq!(direct, peer);
    assert_eq!(packet.as_ref(), b"hello");
    assert_eq!(peer_datagram(&relay, peer, true, b"hello").unwrap().0, server);

    relay.set_enabled(false);
    assert!(relay.active_relayed_addr().is_none());
    assert!(relay.active_ice_credentials().is_none());
    assert!(relay.build_permission_packet(peer.ip()).is_none());
    assert!(peer_datagram(&relay, peer, true, b"hello").is_none());
    assert_eq!(peer_datagram(&relay, peer, false, b"hello").unwrap().0, peer);
    assert!(relay.build_refresh_packet(0).is_some());
}

#[tokio::test]
async fn paired_file_roundtrip_on_loopback() {
    let directory = TestDirectory::new();
    let files = directory.0.join("files");
    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let mut settings = store.state().settings;
    settings.allow_remote_control = true;
    settings.allow_file_transfer = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    settings.file_save_dir = files.to_string_lossy().into_owned();
    store.update_settings(settings);
    let pin = store.state().pin;

    let server = HostServer::new(store.clone());
    let v4 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let host_addr = v4.local_addr().unwrap();
    let socket = crate::stun::DualUdpSocket::from_v4(v4);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        server
            .run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1)
            .await
            .unwrap();
    });

    let (mut rejected, _) = TestUdpClient::handshake(host_addr, "rejected-loopback").await;
    start_upload(&mut rejected, "before-auth", "denied.bin", 0).await;
    let wrong_pin = if pin == "000000" { "111111" } else { "000000" };
    assert!(!authenticate(&mut rejected, Some(wrong_pin.into()), None).await.ok);
    assert!(!files.exists());

    let (mut client, _) = TestUdpClient::handshake(host_addr, "paired-loopback").await;
    let auth = authenticate(&mut client, Some(pin), None).await;
    assert!(auth.ok, "{:?}", auth.error);
    assert!(auth.auth_token.is_some());
    assert_eq!(auth.session_id, client.session_id);

    let data: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let good = FileCompleteMsg {
        transfer_id: "up".into(),
        total_size: data.len() as u64,
        sha256_hex: hex::encode(Sha256::digest(&data)),
        ok: true,
        error: None,
    };
    start_upload(&mut client, "up", "叠境.bin", good.total_size).await;
    for (i, bytes) in data.chunks(48 * 1024).enumerate() {
        send_chunk(&mut client, "up", (i * 48 * 1024) as u64, bytes).await;
    }
    client.send_file(ControlMsgType::FileComplete, &good).await;
    assert!(read_completion(&mut client, "up").await.ok);
    let original = files.join("叠境.bin");
    assert_eq!(std::fs::read(&original).unwrap(), data);

    client
        .send_file(
            ControlMsgType::FileListReq,
            &FileListReq {
                path: files.to_string_lossy().into_owned(),
            },
        )
        .await;
    let (kind, body) = client.recv_file().await;
    assert_eq!(kind, ControlMsgType::FileListResp);
    let listing: FileListResp = serde_json::from_slice(&body).unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].size, good.total_size);

    // Resume from a non-aligned offset and verify the digest covers the original prefix too.
    let offset = 3_219;
    client
        .send_file(
            ControlMsgType::FileDownloadReq,
            &FileDownloadReq {
                transfer_id: "down".into(),
                remote_path: original.to_string_lossy().into_owned(),
                offset,
            },
        )
        .await;
    let mut received = data[..offset as usize].to_vec();
    loop {
        let (kind, body) = client.recv_file().await;
        if kind == ControlMsgType::FileComplete {
            let done: FileCompleteMsg = serde_json::from_slice(&body).unwrap();
            assert_eq!(done.transfer_id, "down");
            assert!(done.ok, "{:?}", done.error);
            assert_eq!(done.total_size, good.total_size);
            assert_eq!(done.sha256_hex, hex::encode(Sha256::digest(&received)));
            break;
        }
        assert_eq!(kind, ControlMsgType::FileChunk);
        let chunk: FileChunkMsg = serde_json::from_slice(&body).unwrap();
        assert_eq!(chunk.transfer_id, "down");
        assert_eq!(chunk.offset, received.len() as u64);
        received.extend(
            base64::engine::general_purpose::STANDARD
                .decode(chunk.data_b64)
                .unwrap(),
        );
    }
    assert_eq!(received, data);

    // v5.1.1: Uploading an existing filename auto-disambiguates to `叠境 (1).bin` without overwriting original.
    let copy_data = b"second-upload";
    let copy_sha = hex::encode(Sha256::digest(copy_data));
    start_upload(&mut client, "collision", "叠境.bin", copy_data.len() as u64).await;
    send_chunk(&mut client, "collision", 0, copy_data).await;
    client
        .send_file(
            ControlMsgType::FileComplete,
            &FileCompleteMsg {
                transfer_id: "collision".into(),
                total_size: copy_data.len() as u64,
                sha256_hex: copy_sha,
                ok: true,
                error: None,
            },
        )
        .await;
    assert!(read_completion(&mut client, "collision").await.ok);
    assert_eq!(std::fs::read(&original).unwrap(), data);
    assert_eq!(std::fs::read(files.join("叠境 (1).bin")).unwrap(), copy_data);

    start_upload(&mut client, "offset", "offset.bin", 2).await;
    send_chunk(&mut client, "offset", 1, b"x").await;
    assert!(!read_completion(&mut client, "offset").await.ok);
    assert!(!files.join("offset.bin").exists());

    start_upload(&mut client, "cancel", "cancel.bin", 2).await;
    send_chunk(&mut client, "cancel", 0, b"x").await;
    client
        .send_file(
            ControlMsgType::FileComplete,
            &file_failure("cancel".into(), "cancelled".into()),
        )
        .await;
    assert!(!read_completion(&mut client, "cancel").await.ok);
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 2);

    let mut settings = store.state().settings;
    settings.allow_file_transfer = false;
    store.update_settings(settings);
    start_upload(&mut client, "disabled", "disabled.bin", 1).await;
    let mut done = read_file_completion(&mut client).await;
    if done.transfer_id == "down" {
        // The prior download can still receive a cancellation when the file switch is turned off.
        assert!(!done.ok);
        assert_eq!(done.error.as_deref(), Some("电脑端已关闭文件传输"));
        done = read_file_completion(&mut client).await;
    }
    assert_eq!(done.transfer_id, "disabled");
    assert!(!done.ok);
    assert_eq!(done.error.as_deref(), Some("电脑端未开启文件传输"));
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 2);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn paired_download_pauses_and_resumes_from_committed_offset() {
    const FIRST_ID: &str = "before-pause";
    const RESUMED_ID: &str = "after-resume";
    let directory = TestDirectory::new();
    let source = directory.0.join("暂停续传.bin");
    let destination = directory.0.join("received.bin");
    let data: Vec<u8> = (0..512 * 1024 + 137).map(|i| (i % 251) as u8).collect();
    std::fs::write(&source, &data).unwrap();
    let expected_hash = file_sha256(&source);

    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_file_transfer = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);
    let pin = store.state().pin;

    let server = HostServer::new(store);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let host_addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        server
            .run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1)
            .await
            .unwrap();
    });
    let (mut client, _) = TestUdpClient::handshake(host_addr, "download-resume-loopback").await;
    assert!(authenticate(&mut client, Some(pin), None).await.ok);

    let request = |transfer_id: &str, offset| FileDownloadReq {
        transfer_id: transfer_id.into(),
        remote_path: source.to_string_lossy().into_owned(),
        offset,
    };
    client
        .send_file(ControlMsgType::FileDownloadReq, &request(FIRST_ID, 0))
        .await;
    let (kind, body) = client.recv_file().await;
    assert_eq!(kind, ControlMsgType::FileChunk);
    let first: FileChunkMsg = serde_json::from_slice(&body).unwrap();
    assert_eq!(first.transfer_id, FIRST_ID);
    assert_eq!(first.offset, 0);
    let mut received = base64::engine::general_purpose::STANDARD
        .decode(first.data_b64)
        .unwrap();
    let resume_offset = received.len();
    assert!(resume_offset > 0 && resume_offset < data.len());
    assert_eq!(received, data[..resume_offset]);

    client
        .send_file(
            ControlMsgType::FileComplete,
            &FileCompleteMsg {
                transfer_id: FIRST_ID.into(),
                total_size: 0,
                sha256_hex: String::new(),
                ok: false,
                error: None,
            },
        )
        .await;
    // The listing response follows cancellation on the same ordered file channel.
    let list_path = directory.0.to_string_lossy().into_owned();
    client
        .send_file(
            ControlMsgType::FileListReq,
            &FileListReq {
                path: list_path.clone(),
            },
        )
        .await;
    let mut old_chunks = 0;
    loop {
        let (kind, body) = client.recv_file().await;
        if kind == ControlMsgType::FileListResp {
            let list: FileListResp = serde_json::from_slice(&body).unwrap();
            assert_eq!(list.path, list_path);
            assert!(list.error.is_none(), "{:?}", list.error);
            break;
        }
        assert_eq!(kind, ControlMsgType::FileChunk);
        let queued: FileChunkMsg = serde_json::from_slice(&body).unwrap();
        assert_eq!(queued.transfer_id, FIRST_ID);
        assert!(queued.offset >= resume_offset as u64);
        old_chunks += 1;
    }

    client
        .send_file(
            ControlMsgType::FileDownloadReq,
            &request(RESUMED_ID, resume_offset as u64),
        )
        .await;
    loop {
        let (kind, body) = client.recv_file().await;
        if kind == ControlMsgType::FileComplete {
            let done: FileCompleteMsg = serde_json::from_slice(&body).unwrap();
            assert_eq!(done.transfer_id, RESUMED_ID);
            assert!(done.ok, "{:?}", done.error);
            assert_eq!(done.total_size, data.len() as u64);
            assert_eq!(done.sha256_hex, expected_hash);
            break;
        }
        assert_eq!(kind, ControlMsgType::FileChunk);
        let chunk: FileChunkMsg = serde_json::from_slice(&body).unwrap();
        assert_eq!(chunk.transfer_id, RESUMED_ID);
        assert_eq!(chunk.offset, received.len() as u64);
        received.extend(
            base64::engine::general_purpose::STANDARD
                .decode(chunk.data_b64)
                .unwrap(),
        );
    }
    assert_eq!(received, data);
    std::fs::write(&destination, received).unwrap();
    assert_eq!(file_sha256(&destination), expected_hash);
    println!(
        "Resumed at {resume_offset} bytes, ignored {old_chunks} queued chunks from the cancelled download, \
         verified {} bytes with SHA-256 {expected_hash}",
        data.len()
    );
    host_task.abort();
    assert!(host_task.await.unwrap_err().is_cancelled());
}

pub(super) fn synthetic_h264_keyframe(width: usize, height: usize) -> (lumadesk_encode::EncodedFrame, String) {
    let mut encoder = VideoEncoder::new(
        EncoderConfig {
            codec: VideoCodecId::H264,
            src_width: width as u32,
            src_height: height as u32,
            out_width: width as u32,
            out_height: height as u32,
            fps: 30,
            bitrate_kbps: 8_000,
            full_range: true,
            hdr10: false,
            yuv444: false,
        },
        None,
        None,
    )
    .unwrap();
    let mut nv12 = vec![128; width * height * 3 / 2];
    for (i, y) in nv12[..width * height].iter_mut().enumerate() {
        let band = (i / width / 30 + i % width / 32) % 2;
        *y = if band == 0 { 40 } else { 200 };
    }
    encoder.force_keyframe();
    let frame = (0..8)
        .flat_map(|i| encoder.encode_nv12(&nv12, 33_333 * i).unwrap())
        .find(|frame| frame.is_keyframe)
        .expect("synthetic capture produced no keyframe");
    (frame, encoder.encoder_name.clone())
}

fn synthetic_stereo_samples() -> Vec<i16> {
    (0..480)
        .flat_map(|i| {
            let sample = ((i as f32 * 0.0576).sin() * 12_000.0) as i16;
            [sample, -sample]
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires a Windows media encoder and FFmpeg on PATH"]
async fn paired_synthetic_media_survives_one_missing_video_shard() {
    const WIDTH: usize = 640;
    const HEIGHT: usize = 360;
    const CODEC: VideoCodecId = VideoCodecId::H264;
    let directory = TestDirectory::new();
    let (frame, encoder_name) = synthetic_h264_keyframe(WIDTH, HEIGHT);
    let shards = packetize_video_frame(
        1,
        frame.timestamp_us,
        CODEC,
        true,
        VIDEO_FLAG_FULL_RANGE,
        &frame.data,
        true,
        0.01,
    )
    .unwrap();
    let k = usize::from(shards[0].data_shards);
    let parity = usize::from(shards[0].parity_shards);
    assert!(k > 1 && parity > 0);

    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    store.update_settings(settings);
    let pin = store.state().pin;
    let server = Arc::new(HostServer::new(store));
    let (observe_pairing, paired) = oneshot::channel();
    *server.paired_media_session.lock().unwrap() = Some(observe_pairing);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let address = udp.local_addr().unwrap();
    let media_socket = DualUdpSocket::from_v4(udp);
    let host_socket = media_socket.clone();
    let host = server.clone();
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        host.run_udp_loop(host_socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1)
            .await
            .unwrap();
    });
    let (mut client, _) = TestUdpClient::handshake(address, "paired-media-loopback").await;
    assert!(authenticate(&mut client, Some(pin), None).await.ok);
    let session = tokio::time::timeout(Duration::from_secs(2), paired)
        .await
        .expect("host did not establish the paired session")
        .unwrap();
    let peer = session.route().peer;
    assert_eq!(peer, client.udp.local_addr().unwrap());
    assert_eq!(session.session_id, client.session_id);
    assert!(!session.route().via_turn);

    let samples = synthetic_stereo_samples();
    let audio = AudioPacket {
        frame_id: 1,
        timestamp_us: frame.timestamp_us,
        codec: AudioCodecId::ImaAdpcm,
        channels: 2,
        sample_rate: 48_000,
        sample_count: 480,
        data: encode_stereo_packet(&samples),
    };
    let packets = [(UdpChannel::Audio, audio.encode())].into_iter().chain(
        shards
            .iter()
            .skip(1)
            .map(|shard| (UdpChannel::Video, shard.encode())),
    );
    assert_eq!(shards[0].shard_index, 0);
    for (channel, payload) in packets {
        let sealed = seal_udp_packet(
            &session.cipher,
            DIRECTION_S2C,
            session.session_id,
            channel,
            session.tx_seq.next(channel),
            &payload,
        )
        .unwrap();
        assert!(sealed.len() <= 1200);
        send_udp_or_turn(&media_socket, &server.turn_mgr, peer, false, &sealed).await;
    }
    let mut recovered = vec![None; k + parity];
    let mut buffer = [0u8; 1500];
    let mut sound = None;
    for _ in 0..shards.len() {
        let (length, sender) =
            tokio::time::timeout(Duration::from_secs(2), client.udp.recv_from(&mut buffer))
                .await
                .expect("paired media datagram did not arrive")
                .unwrap();
        assert_eq!(sender, address);
        let (header, payload) =
            open_udp_packet(&client.cipher, DIRECTION_S2C, &buffer[..length]).unwrap();
        assert_eq!(header.session_id, client.session_id);
        match header.channel {
            UdpChannel::Audio => {
                assert!(sound
                    .replace(AudioPacket::decode(&payload).unwrap())
                    .is_none());
            }
            UdpChannel::Video => {
                let shard = VideoShard::decode(&payload).unwrap();
                assert_eq!(shard.frame_id, 1);
                assert_eq!(shard.codec, CODEC);
                assert!(shard.is_keyframe());
                assert_eq!(shard.timestamp_us, frame.timestamp_us);
                assert_eq!(shard.frame_byte_len as usize, frame.data.len());
                assert!(recovered[usize::from(shard.shard_index)]
                    .replace(shard.data)
                    .is_none());
            }
            other => panic!("unexpected channel on the paired session: {other:?}"),
        }
    }
    assert!(recovered[0].is_none() && recovered[1..].iter().all(Option::is_some));
    lumadesk_proto::fec::decode_missing_data(&mut recovered, k, parity).unwrap();
    let mut keyframe: Vec<u8> = recovered
        .into_iter()
        .take(k)
        .flat_map(Option::unwrap)
        .collect();
    keyframe.truncate(frame.data.len());
    assert_eq!(keyframe, frame.data);

    let video = directory.0.join("reassembled.h264");
    std::fs::write(&video, &keyframe).unwrap();
    let output = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "h264", "-i"])
        .arg(&video)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "pipe:1",
        ])
        .output()
        .expect("FFmpeg must already be available on PATH");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.len(), WIDTH * HEIGHT);
    assert!(output.stdout.iter().max().unwrap() - output.stdout.iter().min().unwrap() > 80);

    let sound = sound.expect("paired audio packet");
    assert_eq!(sound.codec, AudioCodecId::ImaAdpcm);
    assert_eq!(
        (sound.channels, sound.sample_rate, sound.sample_count),
        (2, 48_000, 480)
    );
    assert_eq!(sound.timestamp_us, frame.timestamp_us);
    let decoded = lumadesk_proto::audio_codec::decode_stereo_packet(&sound.data);
    assert_eq!(decoded.len(), samples.len());
    let average_error = decoded
        .iter()
        .zip(&samples)
        .map(|(&actual, &expected)| i16::abs_diff(actual, expected) as usize)
        .sum::<usize>()
        / samples.len();
    assert!(
        average_error < 1800,
        "ADPCM average absolute error: {average_error}"
    );
    println!(
        "Paired H.264 {WIDTH}x{HEIGHT} decoded via FFmpeg ({}); recovered 1 of {k} video data \
         shards with {parity} parity shards; decoded 10 ms stereo ADPCM, average error {average_error}",
        encoder_name
    );
    host_task.abort();
    assert!(host_task.await.unwrap_err().is_cancelled());
}

fn file_sha256(path: &Path) -> String {
    let mut file = File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut bytes = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut bytes).unwrap();
        if read == 0 {
            return hex::encode(hasher.finalize());
        }
        hasher.update(&bytes[..read]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "moves 512 MiB in each direction and uses temporary disk space"]
async fn paired_large_file_roundtrip_with_retry() {
    const MIB: u64 = 1024 * 1024;
    paired_file_roundtrip_with_retry(512 * MIB + 137, 64 * MIB, false, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "applies real wall-clock delay and loss to an isolated paired UDP connection"]
async fn paired_file_roundtrip_under_weak_network() {
    const MIB: u64 = 1024 * 1024;
    tokio::time::timeout(
        Duration::from_secs(180),
        paired_file_roundtrip_with_retry(8 * MIB + 137, MIB, true, None),
    )
    .await
    .expect("weak network file roundtrip timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a Windows media encoder and a real-time isolated weak-link repeat"]
async fn paired_file_and_media_share_the_weak_link() {
    const TOTAL: u64 = 2 * 1024 * 1024 + 137;
    const PROBE: u64 = 256 * 1024;
    let (video, encoder_name) = synthetic_h264_keyframe(640, 360);
    println!("Baseline: file and control traffic only");
    let before =
        paired_file_roundtrip_with_retry(TOTAL, PROBE, true, Some(WeakLinkLoad::FileOnly)).await;
    println!("Loaded: file and control traffic plus synthetic H.264 ({encoder_name}) and ADPCM");
    let after = tokio::time::timeout(
        Duration::from_secs(90),
        paired_file_roundtrip_with_retry(TOTAL, PROBE, true, Some(WeakLinkLoad::FileAndMedia(video))),
    )
    .await
    .expect("media and file traffic did not complete");
    println!(
        "Same weak-link comparison: upload {:.2} -> {:.2}s; download {:.2} -> {:.2}s; \
         maximum reliable control RTT {:.2} -> {:.2} ms",
        before.upload.as_secs_f64(),
        after.upload.as_secs_f64(),
        before.download.as_secs_f64(),
        after.download.as_secs_f64(),
        before.control_max.as_secs_f64() * 1000.0,
        after.control_max.as_secs_f64() * 1000.0,
    );
}

enum WeakLinkLoad {
    FileOnly,
    FileAndMedia(lumadesk_encode::EncodedFrame),
}

#[derive(Default)]
struct WeakControlTrace {
    session: OnceLock<Arc<ActiveSession>>,
    probe_timestamp: AtomicU64,
    attempts: Mutex<Vec<(usize, Instant, bool)>>,
}

impl WeakControlTrace {
    fn record(&self, direction: usize, packet: &[u8], at: Instant, dropped: bool) {
        let timestamp = self.probe_timestamp.load(Ordering::Acquire);
        if timestamp == 0 || packet.len() > 256 {
            return;
        }
        let session = self.session.get().unwrap();
        let (cipher_direction, expected_kind) = if direction == 0 {
            (DIRECTION_C2S, ControlMsgType::Ping)
        } else {
            (DIRECTION_S2C, ControlMsgType::Pong)
        };
        let Ok((header, plaintext)) = open_udp_packet(&session.cipher, cipher_direction, packet) else {
            return;
        };
        if header.session_id != session.session_id || header.channel != UdpChannel::ReliableControl {
            return;
        }
        let Ok(arq) = ArqPacket::decode(&plaintext) else {
            return;
        };
        if arq.stream_id != STREAM_CONTROL {
            return;
        }
        let Ok((kind, body)) = decode_control_payload(&arq.payload) else {
            return;
        };
        if kind == expected_kind
            && serde_json::from_slice::<PingPong>(body)
                .is_ok_and(|ping| ping.client_ts_us == timestamp)
        {
            let mut attempts = self.attempts.lock().unwrap();
            if self.probe_timestamp.load(Ordering::Relaxed) == timestamp {
                attempts.push((direction, at, dropped));
            }
        }
    }
}

async fn measure_reliable_control(
    client: &mut TestUdpClient,
    trace: Option<&WeakControlTrace>,
    phase: &str,
    index: usize,
) -> Duration {
    let ping = PingPong {
        client_ts_us: now_us(),
        server_ts_us: 0,
    };
    let started = Instant::now();
    if let Some(trace) = trace {
        trace.probe_timestamp.store(ping.client_ts_us, Ordering::Release);
    }
    client.send_control(ControlMsgType::Ping, &ping).await;
    let (kind, body) = tokio::time::timeout(Duration::from_secs(1), client.recv_control())
        .await
        .expect("reliable control ping timed out");
    let elapsed = started.elapsed();
    assert_eq!(kind, ControlMsgType::Pong);
    let pong: PingPong = serde_json::from_slice(&body).unwrap();
    assert_eq!(pong.client_ts_us, ping.client_ts_us);
    assert_ne!(pong.server_ts_us, 0);
    if let Some(trace) = trace {
        trace.probe_timestamp.store(0, Ordering::Relaxed);
        let attempts = std::mem::take(&mut *trace.attempts.lock().unwrap());
        for direction in [0, 1] {
            assert!(attempts.iter().any(|(dir, _, dropped)| *dir == direction && !dropped));
        }
        let attempts: Vec<_> = attempts
            .into_iter()
            .map(|(dir, at, dropped)| {
                let direction = if dir == 0 { "ping" } else { "pong" };
                let disposition = if dropped { "drop" } else { "forward" };
                format!(
                    "{direction}:{disposition}@{:.2}",
                    at.duration_since(started).as_secs_f64() * 1_000.0,
                )
            })
            .collect();
        println!(
            "Control [{phase} {index}]: RTT {:.2} ms; host handled at +{:.2} ms; proxy arrivals (ms) {}",
            elapsed.as_secs_f64() * 1_000.0,
            pong.server_ts_us.saturating_sub(ping.client_ts_us) as f64 / 1_000.0,
            attempts.join(", "),
        );
    }
    elapsed
}

struct FileRoundtripTiming {
    upload: Duration,
    download: Duration,
    control_max: Duration,
}

async fn send_concurrent_media(
    server: Arc<HostServer>,
    socket: Arc<DualUdpSocket>,
    session: Arc<ActiveSession>,
    frame: lumadesk_encode::EncodedFrame,
    mut stop: oneshot::Receiver<()>,
) -> (u32, u32) {
    let peer = session.route().peer;
    assert!(peer.ip().is_loopback() && !session.route().via_turn);
    let mut shards = packetize_video_frame(
        1, 0, VideoCodecId::H264, true, VIDEO_FLAG_FULL_RANGE, &frame.data, true, 0.01,
    )
    .unwrap();
    let mut audio = AudioPacket {
        frame_id: 0,
        timestamp_us: 0,
        codec: AudioCodecId::ImaAdpcm,
        channels: 2,
        sample_rate: 48_000,
        sample_count: 480,
        data: encode_stereo_packet(&synthetic_stereo_samples()),
    };
    let mut video_tick = tokio::time::interval(Duration::from_micros(33_333));
    let mut audio_tick = tokio::time::interval(Duration::from_millis(10));
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    audio_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let seal = |channel, payload: &[u8]| {
        let packet = seal_udp_packet(
            &session.cipher,
            DIRECTION_S2C,
            session.session_id,
            channel,
            session.tx_seq.next(channel),
            payload,
        )
        .unwrap();
        assert!(packet.len() <= 1200);
        packet
    };
    let mut frames = 0;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = audio_tick.tick() => {
                audio.frame_id += 1;
                audio.timestamp_us = now_us();
                let packet = seal(UdpChannel::Audio, &audio.encode());
                send_udp_or_turn(&socket, &server.turn_mgr, peer, false, &packet).await;
            }
            _ = video_tick.tick() => {
                frames += 1;
                let timestamp = now_us();
                for shard in &mut shards {
                    shard.frame_id = frames;
                    shard.timestamp_us = timestamp;
                    let packet = seal(UdpChannel::Video, &shard.encode());
                    send_udp_or_turn(&socket, &server.turn_mgr, peer, false, &packet).await;
                }
            }
        }
    }
    (frames, audio.frame_id)
}

fn check_concurrent_media(
    receiver: &mut mpsc::UnboundedReceiver<ObservedMedia>,
    sent_frames: u32,
    sent_audio: u32,
    upload_started: Instant,
    download_started: Instant,
) {
    use std::collections::HashSet;

    let mut frames = HashMap::<u32, (usize, HashSet<u16>)>::new();
    let mut audio_ids = HashSet::new();
    let mut overlap = [[0; 2]; 2];
    let mut audio_gap = Duration::ZERO;
    let mut last_audio = None;
    while let Ok((at, channel, data)) = receiver.try_recv() {
        let phase = usize::from(at >= download_started);
        match channel {
            UdpChannel::Video => {
                let shard = VideoShard::decode(&data).unwrap();
                assert!(shard.is_keyframe() && shard.codec == VideoCodecId::H264);
                let (required, seen) = frames
                    .entry(shard.frame_id)
                    .or_insert_with(|| (usize::from(shard.data_shards), HashSet::new()));
                assert_eq!(*required, usize::from(shard.data_shards));
                assert!(seen.insert(shard.shard_index));
                if at >= upload_started {
                    overlap[phase][0] += 1;
                }
            }
            UdpChannel::Audio => {
                let packet = AudioPacket::decode(&data).unwrap();
                assert_eq!(packet.codec, AudioCodecId::ImaAdpcm);
                assert_eq!((packet.channels, packet.sample_rate, packet.sample_count), (2, 48_000, 480));
                if audio_ids.is_empty() {
                    assert_eq!(lumadesk_proto::audio_codec::decode_stereo_packet(&packet.data).len(), 960);
                }
                assert!(audio_ids.insert(packet.frame_id));
                if let Some(previous) = last_audio {
                    audio_gap = audio_gap.max(at.duration_since(previous));
                }
                last_audio = Some(at);
                if at >= upload_started {
                    overlap[phase][1] += 1;
                }
            }
            _ => unreachable!("only media packets are observed"),
        }
    }
    assert!(overlap.iter().flatten().all(|count| *count > 0), "both upload and download must overlap both media channels");
    let recoverable = frames.values().filter(|(k, have)| have.len() >= *k).count();
    assert!(sent_frames >= 30 && sent_audio >= 100);
    println!(
        "Concurrent media: recoverable video {recoverable}/{sent_frames}, audio {}/{sent_audio}, \
         maximum observed audio packet gap {:.2} ms; video/audio during upload {:?}, during download {:?}",
        audio_ids.len(),
        audio_gap.as_secs_f64() * 1000.0,
        overlap[0],
        overlap[1]
    );
    assert!(recoverable * 100 >= sent_frames as usize * 90);
    assert!(audio_ids.len() * 100 >= sent_audio as usize * 90);
}

async fn paired_file_roundtrip_with_retry(
    total: u64,
    probe_interval: u64,
    weak_network: bool,
    comparison: Option<WeakLinkLoad>,
) -> FileRoundtripTiming {
    const MIB: u64 = 1024 * 1024;
    const CHUNK: usize = 64 * 1024;
    const FILE_NAME: &str = "大文件回归.bin";

    let directory = TestDirectory::new();
    let source = directory.0.join("source.bin");
    let received = directory.0.join("received.bin");
    let files = directory.0.join("host-files");
    let uploaded = files.join(FILE_NAME);
    let mut bytes: Vec<u8> = (0..CHUNK).map(|i| (i % 251) as u8).collect();
    {
        let mut output = File::create(&source).unwrap();
        for offset in (0..total).step_by(CHUNK) {
            bytes[..8].copy_from_slice(&offset.to_le_bytes());
            let count = (total - offset).min(CHUNK as u64) as usize;
            output.write_all(&bytes[..count]).unwrap();
        }
        output.sync_all().unwrap();
    }
    let expected = file_sha256(&source);

    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let mut settings = store.settings();
    settings.allow_remote_control = true;
    settings.allow_file_transfer = true;
    settings.allow_input_control = false;
    settings.allow_clipboard = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    settings.file_save_dir = files.to_string_lossy().into_owned();
    store.update_settings(settings);
    let pin = store.state().pin;

    let server = Arc::new(HostServer::new(store));
    let trace = comparison.as_ref().map(|_| Arc::new(WeakControlTrace::default()));
    let media = match comparison {
        Some(WeakLinkLoad::FileAndMedia(frame)) => Some(frame),
        _ => None,
    };
    assert!(trace.is_none() || weak_network);
    let paired_session = trace.as_ref().map(|_| {
        let (observer, session) = oneshot::channel();
        *server.paired_media_session.lock().unwrap() = Some(observer);
        session
    });
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let host_addr = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let host_socket = socket.clone();
    let host = server.clone();
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        host
            .run_udp_loop(host_socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1)
            .await
            .unwrap();
    });
    let (client_target, network) = if weak_network {
        let proxy_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_socket.local_addr().unwrap();
        let (stop_tx, stop_rx) = oneshot::channel();
        let proxy = tokio::spawn(run_impaired_loopback(
            proxy_socket,
            host_addr,
            stop_rx,
            trace.clone(),
        ));
        (proxy_addr, Some((stop_tx, proxy)))
    } else {
        (host_addr, None)
    };
    let (mut client, _) = TestUdpClient::handshake(client_target, "file-loopback").await;
    assert!(authenticate(&mut client, Some(pin), None).await.ok);
    let paired = if let Some(paired) = paired_session {
        let session = paired.await.expect("accepted test session");
        assert_eq!(session.session_id, client.session_id);
        if let Some(trace) = &trace {
            assert!(trace.session.set(session.clone()).is_ok());
        }
        Some(session)
    } else {
        None
    };

    start_upload(&mut client, "cancelled", FILE_NAME, total).await;
    send_chunk(&mut client, "cancelled", 0, &bytes).await;
    client
        .send_file(
            ControlMsgType::FileComplete,
            &file_failure("cancelled".into(), "cancelled".into()),
        )
        .await;
    assert!(!read_completion(&mut client, "cancelled").await.ok);
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 0);

    start_upload(&mut client, "invalid-hash", FILE_NAME, 3).await;
    send_chunk(&mut client, "invalid-hash", 0, b"abc").await;
    client
        .send_file(
            ControlMsgType::FileComplete,
            &FileCompleteMsg {
                transfer_id: "invalid-hash".into(),
                total_size: 3,
                sha256_hex: "0".repeat(64),
                ok: true,
                error: None,
            },
        )
        .await;
    assert!(!read_completion(&mut client, "invalid-hash").await.ok);
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 0);

    let media_load = if let (Some(frame), Some(session)) = (media, paired) {
        let receiver = client.observe_media();
        let (stop, stopped) = oneshot::channel();
        let worker = tokio::spawn(send_concurrent_media(server, socket, session, frame, stopped));
        Some((stop, worker, receiver))
    } else {
        None
    };

    if let Some(trace) = trace.as_deref() {
        let phase = if media_load.is_some() { "media only" } else { "no file or media" };
        for index in 1..=8 {
            measure_reliable_control(&mut client, Some(trace), phase, index).await;
        }
    }
    let mut input = File::open(&source).unwrap();
    let upload_started = Instant::now();
    start_upload(&mut client, "retry", FILE_NAME, total).await;
    for offset in (0..total).step_by(CHUNK) {
        let count = (total - offset).min(CHUNK as u64) as usize;
        input.read_exact(&mut bytes[..count]).unwrap();
        send_chunk(&mut client, "retry", offset, &bytes[..count]).await;
        client.wait_for_file_ack().await;
        if (offset + count as u64) % probe_interval == 0 {
            println!("Upload reached {} MiB", (offset + count as u64) / MIB);
        }
    }
    client
        .send_file(
            ControlMsgType::FileComplete,
            &FileCompleteMsg {
                transfer_id: "retry".into(),
                total_size: total,
                sha256_hex: expected.clone(),
                ok: true,
                error: None,
            },
        )
        .await;
    let done = read_completion(&mut client, "retry").await;
    assert!(done.ok, "{:?}", done.error);
    assert_eq!(done.sha256_hex, expected);
    assert_eq!(done.total_size, total);
    let upload = upload_started.elapsed();
    println!(
        "Upload committed {total} bytes in {:.2}s",
        upload.as_secs_f64()
    );
    assert_eq!(file_sha256(&uploaded), expected);

    start_upload(&mut client, "duplicate", FILE_NAME, 0).await;
    assert!(!read_completion(&mut client, "duplicate").await.ok);
    let download_started = Instant::now();
    client
        .send_file(
            ControlMsgType::FileDownloadReq,
            &FileDownloadReq {
                transfer_id: "download".into(),
                remote_path: uploaded.to_string_lossy().into_owned(),
                offset: 0,
            },
        )
        .await;
    let mut output = File::create(&received).unwrap();
    let mut offset = 0u64;
    let mut control_rtt_max = Duration::ZERO;
    let mut control_probes = 0;
    loop {
        let (kind, body) = client.recv_file().await;
        if kind == ControlMsgType::FileComplete {
            let done: FileCompleteMsg = serde_json::from_slice(&body).unwrap();
            assert!(done.ok, "{:?}", done.error);
            assert_eq!(done.transfer_id, "download");
            assert_eq!(done.total_size, total);
            assert_eq!(done.sha256_hex, expected);
            break;
        }
        assert_eq!(kind, ControlMsgType::FileChunk);
        let chunk: FileChunkMsg = serde_json::from_slice(&body).unwrap();
        assert_eq!(chunk.transfer_id, "download");
        assert_eq!(chunk.offset, offset);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(chunk.data_b64)
            .unwrap();
        assert!(!decoded.is_empty() && offset + decoded.len() as u64 <= total);
        output.write_all(&decoded).unwrap();
        offset += decoded.len() as u64;
        if offset % probe_interval == 0 {
            println!("Download reached {} MiB", offset / MIB);
            control_probes += 1;
            let phase = if media_load.is_some() { "file and media" } else { "file only" };
            let elapsed = measure_reliable_control(&mut client, trace.as_deref(), phase, control_probes).await;
            control_rtt_max = control_rtt_max.max(elapsed);
        }
    }
    output.sync_all().unwrap();
    drop(output);
    assert_eq!(offset, total);
    let download = download_started.elapsed();
    println!(
        "Download committed {total} bytes in {:.2}s",
        download.as_secs_f64()
    );
    assert_eq!(control_probes, 8);
    println!(
        "{control_probes} reliable control pings during download, maximum RTT {:.2} ms",
        control_rtt_max.as_secs_f64() * 1000.0
    );
    assert_eq!(file_sha256(&received), expected);
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 1);
    println!("Source, host and destination share SHA-256 {expected}; cancellation, retry and collision passed");
    if let Some((stop, worker, mut receiver)) = media_load {
        stop.send(()).unwrap();
        let (sent_frames, sent_audio) = worker.await.unwrap();
        check_concurrent_media(&mut receiver, sent_frames, sent_audio, upload_started, download_started);
    }
    if let Some((stop, proxy)) = network {
        stop.send(()).unwrap();
        let [upstream, downstream] = proxy.await.unwrap();
        for (name, count) in [("Client to host", upstream), ("Host to client", downstream)] {
            assert!(count >= 97, "expected to drop packets in both directions");
            println!("{name}: dropped {}/{count} UDP datagrams", count / 97);
        }
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    FileRoundtripTiming {
        upload,
        download,
        control_max: control_rtt_max,
    }
}

async fn run_impaired_loopback(
    socket: UdpSocket,
    host: SocketAddr,
    mut stop: oneshot::Receiver<()>,
    trace: Option<Arc<WeakControlTrace>>,
) -> [usize; 2] {
    const JITTER_MS: [u64; 6] = [0, 3, 7, 1, 10, 4];
    let socket = Arc::new(socket);
    let mut client = None;
    let mut counts = [0usize; 2];
    let mut buffer = vec![0; 65_536];
    let mut delayed = JoinSet::new();
    println!("Loopback impairment: 20 ms one-way delay + 0-10 ms jitter, drop every 97th datagram per direction");

    loop {
        tokio::select! {
            _ = &mut stop => break,
            Some(sent) = delayed.join_next(), if !delayed.is_empty() => {
                sent.unwrap();
            }
            incoming = socket.recv_from(&mut buffer) => {
                let (len, peer) = incoming.unwrap();
                if !peer.ip().is_loopback() {
                    continue;
                }
                let (direction, target) = if peer == host {
                    (1, client.expect("host reply before client traffic"))
                } else if *client.get_or_insert(peer) == peer {
                    (0, host)
                } else {
                    continue;
                };
                counts[direction] += 1;
                let sequence = counts[direction];
                let dropped = sequence % 97 == 0;
                if let Some(trace) = &trace {
                    trace.record(direction, &buffer[..len], Instant::now(), dropped);
                }
                if dropped {
                    continue;
                }
                assert!(delayed.len() < 512, "test network queue overflow");
                let socket = socket.clone();
                let packet = buffer[..len].to_vec();
                let delay = Duration::from_millis(20 + JITTER_MS[sequence % JITTER_MS.len()]);
                delayed.spawn(async move {
                    tokio::time::sleep(delay).await;
                    assert_eq!(socket.send_to(&packet, target).await.unwrap(), packet.len());
                });
            }
        }
    }
    counts
}

#[tokio::test]
async fn send_webrtc_datagram_skips_private_targets_when_relayed() {
    let directory = TestDirectory::new();
    let store = HostStateStore::load_or_create(directory.0.join("host.json"));
    let server = HostServer::new(store);
    let host_v4 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let dual = DualUdpSocket::from_v4(host_v4);
    *server.udp_socket_ref.lock().unwrap() = Some(dual);

    let turn_server: SocketAddr = "162.159.0.1:443".parse().unwrap();
    let relay_addr: SocketAddr = "198.51.100.20:50000".parse().unwrap();
    server.turn_mgr.set_enabled(true);
    server.turn_mgr.install_allocation(
        turn_server,
        relay_addr,
        crate::turn::TurnIceCredentials {
            turn_url: "turns:turn.cloudflare.com:443?transport=tcp".into(),
            username: "u".into(),
            credential: "p".into(),
        },
        "realm".into(),
        "nonce".into(),
        [0; 16],
        600,
    );

    for blocked in [
        "192.168.1.25:47990",
        "10.0.0.8:47990",
        "172.16.10.2:47990",
        "127.0.0.1:47990",
        "169.254.2.3:47990",
        "[fe80::1]:47990",
        "[fd00::1]:47990",
        "[2001:db8::1]:47990",
    ] {
        server
            .send_webrtc_datagram(relay_addr, blocked.parse().unwrap(), b"stun-check")
            .await
            .unwrap();
        assert!(server.turn_mgr.build_permission_packet(blocked.parse::<SocketAddr>().unwrap().ip()).is_none());
    }
}
