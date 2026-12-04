use super::test_udp_client::TestUdpClient;
use super::*;
use lumadesk_proto::control::FileListResp;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::net::UdpSocket;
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

async fn authenticate(client: &mut TestUdpClient, pin: String) -> AuthResponse {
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
    let (kind, body) = client.recv_control().await;
    assert_eq!(kind, ControlMsgType::AuthResponse);
    serde_json::from_slice(&body).unwrap()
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
        async move { server.run_udp_loop(socket, stun_tx, Arc::default(), turn_tx).await }
    });
    tokio::task::yield_now().await;
    let result = tokio::task::spawn_blocking(move || server.disconnect_and_confirm(Duration::from_secs(1)))
        .await.unwrap();
    assert_eq!(result, Ok(()));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[test]
fn disconnect_confirmation_requires_a_host_reply() {
    let directory = TestDirectory::new();
    let server = HostServer::new(HostStateStore::load_or_create(directory.0.join("host.json")));
    assert_eq!(server.disconnect_and_confirm(Duration::from_millis(20)), Err(DisconnectError::Unavailable));
    let (tx, mut receiver) = mpsc::channel(1);
    *server.force_disconnect_tx.lock().unwrap() = Some(tx);
    assert_eq!(server.disconnect_and_confirm(Duration::from_millis(20)), Err(DisconnectError::TimedOut));
    let (deadline, reply) = receiver.try_recv().unwrap().confirmation.unwrap();
    assert!(Instant::now() >= deadline);
    assert!(reply.send(()).is_err());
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
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 2);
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
            .run_udp_loop(socket, stun_tx, Arc::default(), turn_tx)
            .await
            .unwrap();
    });

    let (mut rejected, _) = TestUdpClient::handshake(host_addr, "rejected-loopback").await;
    start_upload(&mut rejected, "before-auth", "denied.bin", 0).await;
    let wrong_pin = if pin == "000000" { "111111" } else { "000000" };
    assert!(!authenticate(&mut rejected, wrong_pin.into()).await.ok);
    assert!(!files.exists());

    let (mut client, _) = TestUdpClient::handshake(host_addr, "paired-loopback").await;
    let auth = authenticate(&mut client, pin).await;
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

    start_upload(&mut client, "collision", "叠境.bin", 0).await;
    assert!(!read_completion(&mut client, "collision").await.ok);
    assert_eq!(std::fs::read(&original).unwrap(), data);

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
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 1);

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
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}
