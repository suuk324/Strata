use super::*;
use crate::directory::{GroupCardPayload, LanPeerInput};
use crate::session_runner::{
    build_diag_json, decompress_cursor_rgba, AudioReorderBuffer, EVENT_CONTROL, EVENT_CURSOR,
    EVENT_DEVICES, EVENT_GAMEPAD_HAPTICS, EVENT_HUB_STATUS, EVENT_STATE, EVENT_TELEMETRY,
    EVENT_WORKER_TEST,
};
use base64::Engine as _;
use flate2::write::{DeflateEncoder, ZlibEncoder};
use flate2::Compression;
use futures_util::{SinkExt, StreamExt};
use lumadesk_proto::crypto::HostIdentity;
use lumadesk_proto::media::{
    encode_input_batch, CursorPosPacket, InputEvent, UdpChannel, VideoCodecId,
};
use serde_json::{json, Value};
use std::ffi::{c_void, CString};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::CardRecord;
use strata_core::v5::assist::{
    assist_room_id, AssistPinKey, AssistRole, AssistSignalEnvelope,
};
use strata_core::v5::diag::{StunStatus, TurnStatus, V5DiagReport};
use strata_core::v5::lan::{accept_offline, HostAuth, OfflinePeer, OneTimePin};
use strata_core::v5::relay::{TurnMeasurement, TurnProtocol};
use strata_core::v5::session::{
    CursorShape, Received, ReliableStream, VideoFrame, VideoMetadata, FULL_RANGE, HDR10, KEYFRAME,
    YUV444,
};
use strata_core::v5::signal::{
    reject_offer, Mapping, NatProfile, V5Signal,
};
use strata_core::v5::udp::{BufferSizes, InterfaceAddress, NetworkInventory};
use tokio::net::{TcpListener, UdpSocket};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct CapturedEvents {
    events: Mutex<Vec<(u32, Vec<u8>)>>,
    videos: Mutex<Vec<(Vec<u8>, u32, u8, u64, u32, u32)>>,
    audios: Mutex<Vec<Vec<u8>>>,
}

impl CapturedEvents {
    fn callbacks(&self) -> (Callbacks, *mut c_void) {
        (
            Callbacks {
                event: Some(on_event),
                video: Some(on_video),
                audio: Some(on_audio),
            },
            self as *const Self as *mut c_void,
        )
    }

    fn json_events(&self, kind: u32) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k == kind)
            .filter_map(|(_, raw)| serde_json::from_slice::<Value>(raw).ok())
            .collect()
    }

    fn raw_events(&self, kind: u32) -> Vec<Vec<u8>> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, raw)| raw.clone())
            .collect()
    }
}

extern "C" fn on_event(ctx: *mut c_void, kind: u32, data: *const u8, len: usize) {
    let cap = unsafe { &*(ctx as *const CapturedEvents) };
    let slice = if data.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    cap.events.lock().unwrap().push((kind, slice.to_vec()));
}

extern "C" fn on_video(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    flags: u32,
    codec: u8,
    pts_us: u64,
    width: u32,
    height: u32,
) {
    let cap = unsafe { &*(ctx as *const CapturedEvents) };
    let slice = if data.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    cap.videos
        .lock()
        .unwrap()
        .push((slice.to_vec(), flags, codec, pts_us, width, height));
}

extern "C" fn on_audio(ctx: *mut c_void, data: *const u8, len: usize) {
    let cap = unsafe { &*(ctx as *const CapturedEvents) };
    let slice = if data.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    cap.audios.lock().unwrap().push(slice.to_vec());
}

#[test]
fn group_code_generate_and_validate() {
    let ptr = strata_group_generate_code();
    assert!(!ptr.is_null());
    assert!(strata_group_validate_code(ptr));
    strata_free_string(ptr);
    let bad = CString::new("BAD-CODE").unwrap();
    assert!(!strata_group_validate_code(bad.as_ptr()));
}

#[test]
fn directory_merges_group_and_lan_and_computes_wol() {
    let secret = GroupSecret::generate();
    let code = secret.code().to_string();
    let host_id = HostIdentity::generate();
    let host_b64 = base64::engine::general_purpose::STANDARD.encode(host_id.public_bytes());
    let mut dir = DeviceDirectory::new("ipad-self".into(), GroupSecret::from_code(&code).ok());

    let card = GroupCardPayload {
        name: "Workstation".into(),
        os: "Windows".into(),
        gpu: "RTX 4060".into(),
        resolution: "2560x1440".into(),
        fingerprint: host_id.fingerprint(),
        device_code: Some("123456789".into()),
        identity_pub_b64: Some(host_b64),
        mac: Some("AA:BB:CC:DD:EE:FF".into()),
        allow_direct: true,
    };
    let ct = secret
        .seal(&EnvelopeContext::Card { device: "win-1" }, &card)
        .unwrap();
    dir.replace_group_cards(vec![
        CardRecord {
            device_id: "win-1".into(),
            ciphertext: ct,
            online: false,
            updated_at: 100,
        },
        CardRecord {
            device_id: "ipad-self".into(),
            ciphertext: "ignored".into(),
            online: true,
            updated_at: 100,
        },
    ]);

    // Before LAN injection: offline Windows card with wired MAC has no reachable LAN IP -> wol_capable = false
    let snap1 = dir.snapshot();
    assert_eq!(snap1.len(), 1);
    assert_eq!(snap1[0].source, "group");
    assert!(!snap1[0].online);
    assert!(!snap1[0].wol_capable);

    // Inject LAN mDNS peer matching same device_id -> source = "both", wol_capable = true
    assert!(dir.inject_lan_peer(LanPeerInput {
        device_id: "win-1".into(),
        lan_ips: vec!["192.168.1.50".into()],
        ed25519_hex: Some(hex::encode(host_id.public_bytes())),
        ..LanPeerInput::default()
    }));
    let snap2 = dir.snapshot();
    assert_eq!(snap2[0].source, "both");
    assert!(snap2[0].online);
    assert!(snap2[0].lan_reachable);
    assert!(snap2[0].wol_capable);

    // Non-Windows offline LAN device must never report wol_capable = true even with a MAC
    dir.inject_lan_peer(LanPeerInput {
        device_id: "android-1".into(),
        host_name: "Pixel".into(),
        os: Some("Android".into()),
        mac_addr: Some("11:22:33:44:55:66".into()),
        lan_ips: vec!["169.254.10.2".into()],
        ..LanPeerInput::default()
    });
    let snap3 = dir.snapshot();
    let android = snap3.iter().find(|d| d.device_id == "android-1").unwrap();
    assert!(!android.wol_capable);
    assert!(android.usb_reachable);
    assert_eq!(android.source, "lan");
}

#[test]
fn cursor_rgba_decompresses_both_raw_deflate_and_zlib() {
    let rgba = [0xFFu8; 4 * 4 * 4];
    let mut raw_enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    raw_enc.write_all(&rgba).unwrap();
    let raw_shape = CursorShape {
        id: 7,
        width: 4,
        height: 4,
        hotspot_x: 1,
        hotspot_y: 2,
        rgba_deflate: raw_enc.finish().unwrap(),
    };
    assert_eq!(decompress_cursor_rgba(&raw_shape).as_deref(), Some(&rgba[..]));

    let mut zlib_enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    zlib_enc.write_all(&rgba).unwrap();
    let zlib_shape = CursorShape {
        rgba_deflate: zlib_enc.finish().unwrap(),
        ..raw_shape
    };
    assert_eq!(decompress_cursor_rgba(&zlib_shape).as_deref(), Some(&rgba[..]));
}

#[test]
fn diag_report_formats_plain_language_v5_json() {
    let report = V5DiagReport {
        local_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)), 47990),
        nat_profile: Some(NatProfile {
            mapping: Mapping::Symmetric,
            port_stride: Some(4),
        }),
        stun: vec![StunStatus {
            server: "stun.miwifi.com:3478",
            mapped: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)), 50000)),
            rtt: Some(Duration::from_millis(24)),
        }],
        inventory: Some(NetworkInventory {
            local: vec![
                InterfaceAddress {
                    name: "pdp_ip0".into(),
                    ip: IpAddr::V4(Ipv4Addr::new(192, 0, 0, 2)),
                    index: Some(5),
                },
                InterfaceAddress {
                    name: "en0".into(),
                    ip: IpAddr::V6(Ipv6Addr::new(0x2408, 0, 0, 0, 0, 0, 0, 1)),
                    index: Some(1),
                },
            ],
            tun_proxy: false,
            physical_v4: Some(1),
            physical_v6: Some(1),
        }),
        socket_buffers: Some((
            BufferSizes {
                receive_requested: 4 * 1024 * 1024,
                receive_actual: 4 * 1024 * 1024,
                send_actual: 2 * 1024 * 1024,
            },
            BufferSizes {
                receive_requested: 4 * 1024 * 1024,
                receive_actual: 4 * 1024 * 1024,
                send_actual: 2 * 1024 * 1024,
            },
        )),
        custom_turn: Some(TurnStatus {
            host: "turn.example.com".into(),
            protocols: [
                (
                    TurnProtocol::Udp,
                    Some(TurnMeasurement {
                        protocol: TurnProtocol::Udp,
                        rtt: Duration::from_millis(31),
                        sent: 3,
                        received: 3,
                    }),
                ),
                (TurnProtocol::Tcp, None),
                (TurnProtocol::Tls, None),
            ],
        }),
        cloudflare_turn: None,
        recommendations_zh: vec!["开启 IPv6 可免去 5G NAT 端口对撞"],
    };

    let json = build_diag_json(&report);
    assert_eq!(json["nat_mapping"], "symmetric");
    assert_eq!(json["port_stride"], 4);
    assert_eq!(json["clat_detected"], true);
    assert_eq!(json["ipv6_ready"], true);
    assert_eq!(json["udp_rcvbuf_bytes"], 4 * 1024 * 1024);
    assert_eq!(json["custom_turn"]["protocols"][0]["protocol"], "turn_udp");
    assert_eq!(json["custom_turn"]["protocols"][0]["ok"], true);
}

#[test]
fn offline_lan_end_to_end_ffi_media_cursor_telemetry_and_uplink() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let secret_code = GroupSecret::generate().code().to_string();
    let host_identity = HostIdentity::generate();
    let host_pub_hex = hex::encode(host_identity.public_bytes());
    let ctrl_identity = HostIdentity::generate();
    let ctrl_seed_b64 = base64::engine::general_purpose::STANDARD.encode(ctrl_identity.seed_bytes());

    let (host_port, host_rx_task) = rt.block_on(async {
        let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = host_sock.local_addr().unwrap().port();
        let host_id = host_identity.clone();
        let secret_clone = GroupSecret::from_code(&secret_code).unwrap();

        let task = tokio::spawn(async move {
            let peer = OfflinePeer {
                local_id: "win-host",
                peer_id: "ipad-ctrl",
                pinned_peer: ctrl_identity.public_bytes(),
            };
            let mut est = accept_offline(
                &host_sock,
                &peer,
                &host_id,
                HostAuth::Group(&secret_clone),
                crate::session_runner::build_stream_profile(&crate::session_runner::ConnectOptions::default()),
                NatProfile {
                    mapping: Mapping::Cone,
                    port_stride: None,
                },
                tokio::time::Instant::now() + Duration::from_secs(15),
            )
            .await
            .unwrap();

            // Send HDR10 + FullRange + YUV444 + Keyframe video frame
            let video = VideoFrame {
                metadata: VideoMetadata {
                    frame_id: 1,
                    pts_us: 99_887_766,
                    width: 2560,
                    height: 1440,
                    codec: VideoCodecId::Hevc,
                    flags: KEYFRAME | FULL_RANGE | HDR10 | YUV444,
                },
                bytes: vec![0, 0, 0, 1, 0x40, 0x01, 0xAA, 0xBB],
            };
            for pkt in est.session.packetize_video(&video).unwrap() {
                host_sock.send_to(&pkt, est.remote_addr).await.unwrap();
            }

            // Send CursorShape + CursorPosPacket
            let rgba = [0xAAu8; 4 * 2 * 2];
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&rgba).unwrap();
            let shape = CursorShape {
                id: 0x12345678,
                width: 2,
                height: 2,
                hotspot_x: 1,
                hotspot_y: 0,
                rgba_deflate: enc.finish().unwrap(),
            };
            for pkt in est.session.send_cursor_shape(&shape).unwrap() {
                host_sock.send_to(&pkt, est.remote_addr).await.unwrap();
            }
            let pos = CursorPosPacket {
                cursor_seq: 9,
                shape_id: 0x12345678,
                x_norm: 32000,
                y_norm: 16000,
            };
            let pos_pkt = est.session.send_cursor(pos).unwrap();
            host_sock.send_to(&pos_pkt, est.remote_addr).await.unwrap();

            // Send Opus downlink frame + control message
            let opus_pkt = est.session.send_opus(480, &[0xF8, 0xFF, 0xFE]).unwrap();
            host_sock.send_to(&opus_pkt, est.remote_addr).await.unwrap();
            est.session.queue_reliable(
                ReliableStream::Control,
                br#"{"type":"sources","displays":[{"index":0,"width":2560,"height":1440,"primary":true}]}"#,
            );

            let mut got_input = false;
            let mut got_mic = false;
            let mut got_rfi = false;
            let mut got_ctrl = false;
            let mut buf = [0u8; 2048];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
            while tokio::time::Instant::now() < deadline
                && !(got_input && got_mic && got_rfi && got_ctrl)
            {
                let out = est.session.poll_runtime(std::time::Instant::now(), 10_000, 10_000).unwrap();
                for p in out.datagrams {
                    host_sock.send_to(&p.bytes, est.remote_addr).await.unwrap();
                }
                if let Ok(Ok((n, _))) =
                    tokio::time::timeout(Duration::from_millis(40), host_sock.recv_from(&mut buf))
                        .await
                {
                    if let Ok(rec) = est.session.receive(&buf[..n]) {
                        match rec {
                            Received::Input(evs) => {
                                if !evs.is_empty() {
                                    got_input = true;
                                }
                            }
                            Received::Realtime(UdpChannel::Microphone, opus) => {
                                if opus == vec![0xDE, 0xAD, 0xBE, 0xEF] {
                                    got_mic = true;
                                }
                            }
                            Received::Rfi(_) => got_rfi = true,
                            Received::Reliable(ReliableStream::Control, msgs) => {
                                for m in msgs {
                                    if String::from_utf8_lossy(&m).contains("sources") {
                                        got_ctrl = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            (got_input, got_mic, got_rfi, got_ctrl)
        });
        (port, task)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();

    let group_cfg = CString::new(
        json!({
            "group_code": "",
            "device_id": "ipad-ctrl",
            "ed25519_seed_b64": ctrl_seed_b64,
        })
        .to_string(),
    )
    .unwrap();
    let group = strata_group_start(group_cfg.as_ptr(), cbs, ctx);
    assert!(!group.is_null());

    let peer_json = CString::new(
        json!({
            "device_id": "win-host",
            "host_name": "GamingPC",
            "os": "Windows",
            "mac_addr": "AA:BB:CC:DD:EE:FF",
            "lan_ips": ["127.0.0.1"],
            "media_port": host_port,
            "ed25519_hex": host_pub_hex,
        })
        .to_string(),
    )
    .unwrap();
    assert!(strata_group_inject_lan_peer(group, peer_json.as_ptr()));
    assert!(!cap.json_events(EVENT_DEVICES).is_empty());

    let opts = CString::new(
        json!({
            "mode": "lan",
            "peer_id": "win-host",
            "group_code": secret_code,
            "ed25519_seed_b64": ctrl_seed_b64,
            "local_device_id": "ipad-ctrl",
        })
        .to_string(),
    )
    .unwrap();
    let rtc = strata_rtc_connect_v5(group, opts.as_ptr(), cbs, ctx);
    assert!(!rtc.is_null());

    // Wait up to 3s for video, cursor shape+pos, control, and >=550ms real telemetry snapshot
    for _ in 0..45 {
        if !cap.videos.lock().unwrap().is_empty()
            && !cap.raw_events(EVENT_CURSOR).is_empty()
            && !cap.json_events(EVENT_TELEMETRY).is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(35));
    }

    // Exercise B3 binary Opus mic, binary input batch, keyframe RFI, and control JSON
    let bin_input = encode_input_batch(&[InputEvent::MouseMoveAbs {
        x_norm: 1000,
        y_norm: 2000,
    }]);
    assert!(strata_rtc_send_input_bin(rtc, bin_input.as_ptr(), bin_input.len()));
    let mic_opus = [0xDEu8, 0xAD, 0xBE, 0xEF];
    assert!(strata_rtc_send_mic_opus(rtc, mic_opus.as_ptr(), mic_opus.len()));
    assert!(strata_rtc_request_keyframe(rtc, 1, false));
    let ctrl_json = CString::new(r#"{"type":"sources"}"#).unwrap();
    assert!(strata_rtc_send_control(rtc, ctrl_json.as_ptr()));

    let (got_input, got_mic, got_rfi, got_ctrl) = rt.block_on(host_rx_task).unwrap();
    assert!(got_input, "expected binary InputEvent on Stream 0");
    assert!(got_mic, "expected binary Opus microphone on Stream 0");
    assert!(got_rfi, "expected RFI request on UdpChannel::KeyframeReq");
    assert!(got_ctrl, "expected Stream 1 control JSON");

    // Verify B2 video flags
    let videos = cap.videos.lock().unwrap();
    assert!(!videos.is_empty());
    let (_, flags, codec, pts, w, h) = videos[0];
    assert_eq!(
        flags,
        u32::from(KEYFRAME | FULL_RANGE | HDR10 | YUV444)
    );
    assert_eq!(codec, 2);
    assert_eq!(pts, 99_887_766);
    assert_eq!((w, h), (2560, 1440));
    drop(videos);

    // Verify Audio downlink
    assert!(!cap.audios.lock().unwrap().is_empty());

    // Verify B1 Cursor kind=5 shape (0x02) + position (0x01)
    let cursors = cap.raw_events(EVENT_CURSOR);
    assert!(cursors.iter().any(|c| c.first() == Some(&0x02) && c.len() == 13 + 16));
    assert!(cursors.iter().any(|c| c.first() == Some(&0x01) && c.len() == 14 && c[1] == 1));

    // Verify Telemetry kind=4 real metrics
    let telems = cap.json_events(EVENT_TELEMETRY);
    assert!(!telems.is_empty());
    assert_eq!(telems[0]["route_kind"], "lan");
    assert_eq!(telems[0]["codec"], "hevc_10bit_hdr");
    assert_eq!(telems[0]["resolution"], "2560x1440");

    // Verify Stream 1/2 Control JSON forwarding
    assert!(!cap.json_events(EVENT_CONTROL).is_empty());

    strata_rtc_disconnect(rtc);
    strata_rtc_destroy(rtc);
    strata_group_destroy(group);
}

#[test]
fn headless_and_manual_pin_mode_work_via_ffi() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let host_identity = HostIdentity::generate();
    let host_pub_hex = hex::encode(host_identity.public_bytes());
    let ctrl_identity = HostIdentity::generate();
    let ctrl_seed_b64 = base64::engine::general_purpose::STANDARD.encode(ctrl_identity.seed_bytes());
    let (pin_digits, mut pin_verifier) = OneTimePin::issue(tokio::time::Instant::now());
    let salt_hex = hex::encode(pin_verifier.salt);

    let (port, host_task) = rt.block_on(async move {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = sock.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let peer = OfflinePeer {
                local_id: "manual-pc",
                peer_id: "manual-pc",
                pinned_peer: ctrl_identity.public_bytes(),
            };
            let profile =
                crate::session_runner::build_stream_profile(&crate::session_runner::ConnectOptions {
                    stream_mode: "headless".into(),
                    ..Default::default()
                });
            let mut est = accept_offline(
                &sock,
                &peer,
                &host_identity,
                HostAuth::Pin(&mut pin_verifier),
                profile,
                NatProfile {
                    mapping: Mapping::Cone,
                    port_stride: None,
                },
                tokio::time::Instant::now() + Duration::from_secs(15),
            )
            .await
            .unwrap();
            assert!(est
                .session
                .send_realtime(UdpChannel::KeyframeReq, b"R5")
                .is_err());
            est.session.queue_reliable(
                ReliableStream::Control,
                br#"{"type":"terminal_opened","term_id":1}"#,
            );
            let mut buf = [0u8; 1500];
            let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
            while tokio::time::Instant::now() < deadline {
                let out = est.session.poll_runtime(std::time::Instant::now(), 10_000, 10_000).unwrap();
                for p in out.datagrams {
                    sock.send_to(&p.bytes, est.remote_addr).await.unwrap();
                }
                if let Ok(Ok((n, _))) =
                    tokio::time::timeout(Duration::from_millis(25), sock.recv_from(&mut buf)).await
                {
                    let _ = est.session.receive(&buf[..n]);
                }
            }
        });
        (port, task)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let opts = CString::new(
        json!({
            "mode": "manual_ip",
            "stream_mode": "headless",
            "manual_endpoint": format!("127.0.0.1:{port}"),
            "device_code": "manual-pc",
            "pin": pin_digits.as_str(),
            "pin_salt_hex": salt_hex,
            "ed25519_hex": host_pub_hex,
            "local_device_id": "manual-pc",
            "ed25519_seed_b64": ctrl_seed_b64,
        })
        .to_string(),
    )
    .unwrap();
    let rtc = strata_rtc_connect_headless(std::ptr::null_mut(), opts.as_ptr(), cbs, ctx);
    assert!(!rtc.is_null());

    rt.block_on(host_task).unwrap();
    std::thread::sleep(Duration::from_millis(80));

    let states = cap.json_events(EVENT_STATE);
    assert!(states
        .iter()
        .any(|s| s["state"] == "connected_lan" && s["mode"] == "headless"));
    let ctrls = cap.json_events(EVENT_CONTROL);
    assert!(ctrls.iter().any(|c| c["type"] == "terminal_opened"));
    assert!(cap.videos.lock().unwrap().is_empty());

    strata_rtc_destroy(rtc);
}

#[test]
fn assist_mode_emits_5g_state_and_exchanges_signal_over_worker_ws() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let host_id = HostIdentity::generate();
    let code = "123456789";
    let pin = "654321";
    let room = assist_room_id(code).unwrap();
    let pin_key = AssistPinKey::derive(code, pin).unwrap();

    let (ws_url, server_task) = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("ws://{addr}");
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // Receive encrypted Controller offer envelope and reject cleanly via encrypted Host answer
            let msg = ws.next().await.unwrap().unwrap();
            let env: AssistSignalEnvelope = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            let V5Signal::SessionOffer(offer) =
                pin_key.open(AssistRole::Controller, None, &env, 60).unwrap()
            else {
                panic!("expected offer");
            };
            let rejected = reject_offer(
                &offer,
                &host_id,
                "mock-assist-verified",
                NatProfile {
                    mapping: Mapping::Symmetric,
                    port_stride: Some(2),
                },
                offer.initial_stream_profile.clone(),
            )
            .unwrap();
            let reply_env = pin_key
                .seal(
                    AssistRole::Host,
                    &env.session,
                    &V5Signal::SessionAnswer(rejected),
                    Some(&host_id),
                )
                .unwrap();
            ws.send(Message::Text(serde_json::to_string(&reply_env).unwrap()))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(250)).await;
            let _ = room;
        });
        (url, srv)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let opts = CString::new(
        json!({
            "mode": "assist",
            "device_code": code,
            "pin": pin,
            "assist_worker_url": ws_url,
        })
        .to_string(),
    )
    .unwrap();
    let rtc = strata_rtc_connect_assist(opts.as_ptr(), cbs, ctx);
    assert!(!rtc.is_null());

    rt.block_on(server_task).unwrap();
    for _ in 0..30 {
        if cap
            .json_events(EVENT_STATE)
            .iter()
            .any(|s| s["state"] == "disconnected")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let states = cap.json_events(EVENT_STATE);
    assert!(states.iter().any(|s| s["state"] == "punching_5g"));
    assert!(states
        .iter()
        .any(|s| s["state"] == "disconnected"
            && s["detail"]
                .as_str()
                .is_some_and(|d| d.contains("mock-assist-verified"))),
        "unexpected assist states: {states:?}"
    );

    strata_rtc_destroy(rtc);
}

#[test]
fn ffi_legacy_fake_worker_domains_sanitize_and_assist_defaults_to_cn_emqx() {
    use crate::session_runner::select_assist_signaling;
    use strata_core::v5::assist::AssistSignaling;

    let mut opts = ConnectOptions::default();
    assert!(matches!(
        select_assist_signaling(&opts),
        AssistSignaling::Emqx(url) if url == "wss://broker-cn.emqx.io:8084/mqtt"
    ));

    opts.worker_url = "https://signal.strata-remote.workers.dev".into();
    opts.assist_worker_url = "https://signal.strata.example/".into();
    assert!(matches!(
        select_assist_signaling(&opts),
        AssistSignaling::Emqx(url) if url == "wss://broker-cn.emqx.io:8084/mqtt"
    ));

    opts.assist_worker_url = "".into();
    opts.worker_url = "https://signal.lumadesk.workers.dev".into();
    assert!(matches!(
        select_assist_signaling(&opts),
        AssistSignaling::Emqx(url) if url == "wss://broker-cn.emqx.io:8084/mqtt"
    ));

    opts.assist_mqtt_url = "wss://custom-emqx.example.org:8084/mqtt".into();
    assert!(matches!(
        select_assist_signaling(&opts),
        AssistSignaling::Emqx(url) if url == "wss://custom-emqx.example.org:8084/mqtt"
    ));

    opts.assist_worker_url = "https://custom-worker.workers.dev".into();
    assert!(matches!(
        select_assist_signaling(&opts),
        AssistSignaling::Worker(url) if url == "https://custom-worker.workers.dev"
    ));

    let secret = GroupSecret::generate();
    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let cfg = CString::new(
        json!({
            "group_code": secret.code().as_str(),
            "worker": "https://signal.strata-remote.workers.dev",
            "mqtt": "wss://broker-cn.emqx.io:8084/mqtt",
            "local_device_id": "ffi-test-controller",
        })
        .to_string(),
    )
    .unwrap();
    let grp = strata_group_start(cfg.as_ptr(), cbs, ctx);
    assert!(!grp.is_null());
    let snap = build_group_context(grp, &ConnectOptions::default());
    assert!(snap.worker_url.is_empty(), "legacy fake worker leaked into group handle: {}", snap.worker_url);
    assert!(snap.hub_cmd_tx.is_some());
    assert!(snap.hub_signal_tx.is_some());
    strata_group_destroy(grp);
}

#[test]
fn ffi_group_wan_reuses_existing_hub_signaling_channel_without_second_socket() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let secret = GroupSecret::generate();
    let host_id = HostIdentity::generate();
    let host_device_id = "host-reuse-1";
    let ctrl_device_id = "ctrl-reuse-1";

    let host_card = GroupCardPayload {
        name: "StudioPC".into(),
        os: "Windows".into(),
        gpu: "RTX 4090".into(),
        resolution: "1920x1080".into(),
        fingerprint: host_id.fingerprint(),
        device_code: Some("123456789".into()),
        identity_pub_b64: Some(base64::engine::general_purpose::STANDARD.encode(host_id.public_bytes())),
        mac: None,
        allow_direct: true,
    };
    let card_cipher = secret
        .seal(&EnvelopeContext::Card { device: host_device_id }, &host_card)
        .unwrap();

    let ws_accepts = Arc::new(AtomicUsize::new(0));
    let ws_accepts_srv = ws_accepts.clone();
    let secret_srv = GroupSecret::from_code(&secret.code()).unwrap();
    let host_id_srv = host_id.clone();

    let (ws_url, server_task) = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let srv = tokio::spawn(async move {
            let accept_count = &ws_accepts_srv;
            let (stream, _) = listener.accept().await.unwrap();
            accept_count.fetch_add(1, Ordering::SeqCst);
            let mut ws = accept_async(stream).await.unwrap();
            let cards_msg = json!({
                "type": "cards",
                "cards": [{
                    "device_id": host_device_id,
                    "ciphertext": card_cipher,
                    "updated_at": 1000,
                    "online": true,
                }]
            });
            ws.send(Message::Text(cards_msg.to_string())).await.unwrap();

            // Fail if a duplicate second WebSocket connection arrives!
            loop {
                tokio::select! {
                    biased;
                    extra = listener.accept() => {
                        if extra.is_ok() {
                            accept_count.fetch_add(1, Ordering::SeqCst);
                        }
                        break;
                    }
                    msg = ws.next() => {
                        let Some(Ok(Message::Text(txt))) = msg else { break; };
                        let cmd: Value = serde_json::from_str(&txt).unwrap();
                        if cmd["type"] == "rtc_signal" {
                            let target = cmd["target_device_id"].as_str().unwrap();
                            let session_label = cmd["session_id"].as_str().unwrap();
                            let ciphertext = cmd["ciphertext"].as_str().unwrap();
                            if target == host_device_id {
                                let V5Signal::SessionOffer(offer) = secret_srv
                                    .open(
                                        &EnvelopeContext::Signal {
                                            sender: ctrl_device_id,
                                            recipient: host_device_id,
                                            session: session_label,
                                        },
                                        ciphertext,
                                    )
                                    .unwrap()
                                else {
                                    panic!("expected SessionOffer");
                                };
                                let rejected = reject_offer(
                                    &offer,
                                    &host_id_srv,
                                    "mock-group-reused-single-hub",
                                    NatProfile {
                                        mapping: Mapping::Cone,
                                        port_stride: None,
                                    },
                                    offer.initial_stream_profile.clone(),
                                )
                                .unwrap();
                                let reply_cipher = secret_srv
                                    .seal(
                                        &EnvelopeContext::Signal {
                                            sender: host_device_id,
                                            recipient: ctrl_device_id,
                                            session: session_label,
                                        },
                                        &V5Signal::SessionAnswer(rejected),
                                    )
                                    .unwrap();
                                let relay_event = json!({
                                    "type": "rtc_signal",
                                    "device_id": host_device_id,
                                    "target_device_id": ctrl_device_id,
                                    "session_id": session_label,
                                    "ciphertext": reply_cipher,
                                });
                                ws.send(Message::Text(relay_event.to_string())).await.unwrap();
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                break;
                            }
                        }
                    }
                }
            }
        });
        (url, srv)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let ctrl_seed = base64::engine::general_purpose::STANDARD.encode(HostIdentity::generate().seed_bytes());
    let cfg = CString::new(
        json!({
            "group_code": secret.code().as_str(),
            "worker": ws_url,
            "local_device_id": ctrl_device_id,
            "ed25519_seed_b64": ctrl_seed,
        })
        .to_string(),
    )
    .unwrap();
    let grp = strata_group_start(cfg.as_ptr(), cbs, ctx);
    assert!(!grp.is_null());

    for _ in 0..40 {
        if cap
            .json_events(EVENT_DEVICES)
            .iter()
            .any(|v| v.as_array().is_some_and(|a| a.iter().any(|d| d["device_id"] == host_device_id)))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let connect_opts = CString::new(
        json!({
            "mode": "group_wan",
            "peer_id": host_device_id,
            "group_code": secret.code().as_str(),
            "local_device_id": ctrl_device_id,
            "mqtt_url": "wss://broker-cn.emqx.io:8084/mqtt",
        })
        .to_string(),
    )
    .unwrap();
    let rtc = strata_rtc_connect_v5(grp, connect_opts.as_ptr(), cbs, ctx);
    assert!(!rtc.is_null());

    rt.block_on(server_task).unwrap();
    for _ in 0..40 {
        if cap
            .json_events(EVENT_STATE)
            .iter()
            .any(|s| s["state"] == "disconnected")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    assert_eq!(ws_accepts.load(Ordering::SeqCst), 1, "must reuse single GroupHub WebSocket");
    let states = cap.json_events(EVENT_STATE);
    assert!(states
        .iter()
        .any(|s| s["state"] == "disconnected"
            && s["detail"]
                .as_str()
                .is_some_and(|d| d.contains("mock-group-reused-single-hub"))),
        "unexpected group_wan states: {states:?}"
    );

    strata_rtc_destroy(rtc);
    strata_group_destroy(grp);
}

#[test]
fn v5_0_2_route_labels_and_allow_direct_wol_gating() {
    use crate::session_runner::direct_kind_label;
    use strata_core::v5::nat::DirectKind;

    assert_eq!(direct_kind_label(DirectKind::Usb), "usb");
    assert_eq!(direct_kind_label(DirectKind::Lan), "lan");
    assert_eq!(direct_kind_label(DirectKind::Mesh), "mesh");
    assert_eq!(direct_kind_label(DirectKind::Ipv6), "ipv6_direct");
    assert_eq!(direct_kind_label(DirectKind::Upnp), "p2p");
    assert_eq!(direct_kind_label(DirectKind::Reflexive), "p2p");
    assert_eq!(direct_kind_label(DirectKind::Birthday), "p2p");

    let secret = GroupSecret::generate();
    let code = secret.code().to_string();
    let host_id = HostIdentity::generate();
    let mut dir = DeviceDirectory::new("viewer-pc".into(), GroupSecret::from_code(&code).ok());

    let mk_card = |device: &str, name: &str, os: &str, allow_direct: bool| {
        let card = GroupCardPayload {
            name: name.into(),
            os: os.into(),
            gpu: String::new(),
            resolution: String::new(),
            fingerprint: "fp".into(),
            device_code: None,
            identity_pub_b64: Some(base64::engine::general_purpose::STANDARD.encode(host_id.public_bytes())),
            mac: Some("AA:BB:CC:DD:EE:FF".into()),
            allow_direct,
        };
        let ctx = EnvelopeContext::Card { device };
        secret.seal(&ctx, &card).unwrap()
    };

    dir.replace_group_cards(vec![
        CardRecord {
            device_id: "ios-ctrl".into(),
            ciphertext: mk_card("ios-ctrl", "iPhone", "iOS", false),
            online: true,
            updated_at: 200,
        },
        CardRecord {
            device_id: "win-host".into(),
            ciphertext: mk_card("win-host", "Studio", "Windows", true),
            online: true,
            updated_at: 200,
        },
    ]);

    let snap = dir.snapshot();
    let ios = snap.iter().find(|d| d.device_id == "ios-ctrl").unwrap();
    assert!(!ios.allow_direct);
    assert!(!ios.wol_capable);

    // Online Windows peer must NOT expose WoL while online!
    let win = snap.iter().find(|d| d.device_id == "win-host").unwrap();
    assert!(win.allow_direct);
    assert!(!win.wol_capable);
}

#[test]
fn v5_0_3_hot_upgrade_single_switch_and_client_silent_timeout() {
    use crate::session_runner::{is_peer_silent_timed_out, PendingUpgradeGate};

    // 1) path ready BEFORE route_drain: wait for route_drain, switch ONCE on drain, never twice!
    let t0 = std::time::Instant::now();
    let mut gate = PendingUpgradeGate::<&'static str>::default();
    assert_eq!(gate.on_path_ready("p2p", t0, Duration::from_millis(800)), None);
    assert!(gate.upgrading && !gate.switched);
    assert_eq!(gate.on_route_drain(), Some("p2p"));
    assert!(gate.switched && !gate.upgrading);
    // Repeated drain or path updates or deadline must NOT trigger a second switch
    assert_eq!(gate.on_route_drain(), None);
    assert_eq!(gate.on_path_ready("p2p-2", t0 + Duration::from_millis(10), Duration::from_millis(800)), None);
    assert_eq!(gate.poll_deadline(t0 + Duration::from_secs(2)), None);

    // 2) route_drain BEFORE path ready: switch immediately once path becomes ready
    let mut gate2 = PendingUpgradeGate::<&'static str>::default();
    assert_eq!(gate2.on_route_drain(), None);
    assert!(gate2.upgrading && !gate2.switched);
    assert_eq!(gate2.on_path_ready("lan", t0, Duration::from_millis(800)), Some("lan"));
    assert!(gate2.switched && !gate2.upgrading);
    assert_eq!(gate2.on_route_drain(), None);

    // 3) dropped route_drain fallback fires once after 800ms grace
    let mut gate3 = PendingUpgradeGate::<&'static str>::default();
    assert_eq!(gate3.on_path_ready("p2p", t0, Duration::from_millis(800)), None);
    assert_eq!(gate3.poll_deadline(t0 + Duration::from_millis(799)), None);
    assert_eq!(gate3.poll_deadline(t0 + Duration::from_millis(800)), Some("p2p"));
    assert_eq!(gate3.poll_deadline(t0 + Duration::from_secs(1)), None);

    // 4) silent peer timeout threshold (15s)
    assert!(!is_peer_silent_timed_out(
        t0,
        t0 + Duration::from_millis(14_999),
        Duration::from_secs(15)
    ));
    assert!(is_peer_silent_timed_out(
        t0,
        t0 + Duration::from_secs(15),
        Duration::from_secs(15)
    ));
}

#[tokio::test]
async fn v5_0_5_recover_with_backoff_schedule_and_instant_disconnect_cancel() {
    use crate::session_runner::{recover_with_backoff, CancelReason, RecoveryOutcome};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    // 1) Retry schedule: attempt 1 -> +450ms -> attempt 2 -> +900ms -> attempt 3 succeeds.
    let (_tx1, mut rx1) = mpsc::channel(8);
    let attempts = Arc::new(AtomicUsize::new(0));
    let timestamps = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let a_clone = attempts.clone();
    let t_clone = timestamps.clone();
    let outcome = recover_with_backoff(&mut rx1, || {
        let a = a_clone.clone();
        let t = t_clone.clone();
        async move {
            t.lock().unwrap().push(Instant::now());
            let n = a.fetch_add(1, Ordering::SeqCst) + 1;
            if n < 3 {
                anyhow::bail!("transient failure {n}");
            }
            Ok(42usize)
        }
    })
    .await
    .unwrap();
    assert!(matches!(outcome, RecoveryOutcome::Connected(42)));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    let ts = timestamps.lock().unwrap();
    assert_eq!(ts.len(), 3);
    let gap1 = ts[1].duration_since(ts[0]);
    let gap2 = ts[2].duration_since(ts[1]);
    assert!(
        gap1 >= Duration::from_millis(400),
        "expected >=450ms first backoff, got {gap1:?}"
    );
    assert!(
        gap2 >= Duration::from_millis(820),
        "expected >=900ms second backoff, got {gap2:?}"
    );

    // 2) Disconnect during 450ms backoff sleep aborts immediately without waiting 450ms.
    let (tx2, mut rx2) = mpsc::channel(8);
    let started = Instant::now();
    let trigger = tx2.clone();
    let outcome2 = recover_with_backoff(&mut rx2, || {
        let trigger = trigger.clone();
        async move {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = trigger.send(SessionCommand::Disconnect).await;
            });
            Err::<(), _>(anyhow::anyhow!("nic not ready"))
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        outcome2,
        RecoveryOutcome::Cancelled(CancelReason::Disconnected)
    ));
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "Disconnect during backoff took too long: {:?}",
        started.elapsed()
    );

    // 3) Disconnect preceded by InputEvents during a stalled attempt aborts immediately.
    let (tx3, mut rx3) = mpsc::channel(8);
    tx3.send(SessionCommand::InputEvents(Vec::new())).await.unwrap();
    let trigger3 = tx3.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = trigger3.send(SessionCommand::Disconnect).await;
    });
    let started3 = Instant::now();
    let outcome3 = recover_with_backoff(&mut rx3, || async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .unwrap();
    assert!(matches!(
        outcome3,
        RecoveryOutcome::Cancelled(CancelReason::Disconnected)
    ));
    assert!(
        started3.elapsed() < Duration::from_millis(250),
        "Disconnect during hung attempt took too long: {:?}",
        started3.elapsed()
    );
}

#[tokio::test]
async fn v5_0_5_recovering_group_wan_ignores_shared_hub_and_opens_fresh_socket() {
    use crate::session_runner::{build_stream_profile, connect_mode_group_wan};

    let secret = GroupSecret::generate();
    let host_id = HostIdentity::generate();
    let ctrl_id = HostIdentity::generate();
    let host_dev = "host-rec-1";
    let ctrl_dev = "ctrl-rec-1";

    let secret_srv = GroupSecret::from_code(&secret.code()).unwrap();
    let host_srv = host_id.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("http://{}", listener.local_addr().unwrap());

    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(&txt).unwrap();
            if cmd["type"] == "rtc_signal" {
                let target = cmd["target_device_id"].as_str().unwrap();
                let session_label = cmd["session_id"].as_str().unwrap();
                let ciphertext = cmd["ciphertext"].as_str().unwrap();
                if target == host_dev {
                    let V5Signal::SessionOffer(offer) = secret_srv
                        .open(
                            &EnvelopeContext::Signal {
                                sender: ctrl_dev,
                                recipient: host_dev,
                                session: session_label,
                            },
                            ciphertext,
                        )
                        .unwrap()
                    else {
                        panic!("expected SessionOffer");
                    };
                    let rejected = reject_offer(
                        &offer,
                        &host_srv,
                        "fresh-owned-hub-used",
                        NatProfile {
                            mapping: Mapping::Cone,
                            port_stride: None,
                        },
                        offer.initial_stream_profile.clone(),
                    )
                    .unwrap();
                    let reply_cipher = secret_srv
                        .seal(
                            &EnvelopeContext::Signal {
                                sender: host_dev,
                                recipient: ctrl_dev,
                                session: session_label,
                            },
                            &V5Signal::SessionAnswer(rejected),
                        )
                        .unwrap();
                    let relay_event = json!({
                        "type": "rtc_signal",
                        "device_id": host_dev,
                        "target_device_id": ctrl_dev,
                        "session_id": session_label,
                        "ciphertext": reply_cipher,
                    });
                    ws.send(Message::Text(relay_event.to_string())).await.unwrap();
                    break;
                }
            }
        }
    });

    // Provide a stale Shared hub channel that never reads or emits events; recovering=true must bypass it.
    let (stale_cmd_tx, mut stale_cmd_rx) = mpsc::channel(8);
    let (stale_sig_tx, _) = broadcast::channel(8);
    let group_ctx = GroupContextSnapshot {
        group_code: secret.code().to_string(),
        worker_url: ws_url,
        mqtt_url: String::new(),
        local_device_id: ctrl_dev.into(),
        identity: Some(ctrl_id.clone()),
        pinned_peer: Some(host_id.public_bytes()),
        offline: None,
        hub_cmd_tx: Some(stale_cmd_tx),
        hub_signal_tx: Some(stale_sig_tx),
    };
    let opts = ConnectOptions {
        mode: "group_wan".into(),
        peer_id: host_dev.into(),
        local_device_id: ctrl_dev.into(),
        group_code: secret.code().to_string(),
        ..Default::default()
    };
    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let sink = CallbackSink::new(cbs.into(), ctx, Arc::new(AtomicBool::new(true)));
    let profile = build_stream_profile(&opts);

    let err = match tokio::time::timeout(
        Duration::from_secs(5),
        connect_mode_group_wan(
            &opts,
            &group_ctx,
            &secret,
            ctrl_dev,
            &ctrl_id,
            &profile,
            &sink,
            true,
        ),
    )
    .await
    .unwrap()
    {
        Ok(_) => panic!("expected rejected offer from fresh owned hub"),
        Err(err) => err,
    };

    server_task.await.unwrap();
    assert!(
        format!("{err:#}").contains("fresh-owned-hub-used"),
        "expected fresh owned hub response, got: {err:#}"
    );
    assert!(
        stale_cmd_rx.try_recv().is_err(),
        "recovering=true must not publish SessionOffer onto the stale Shared hub"
    );
}

#[tokio::test]
async fn v5_0_5_try_network_roam_two_waves_and_aead_validation() {
    use crate::session_runner::{try_network_roam, ActiveTransport, EstablishedSession};
    use strata_core::v5::lan::{connect_offline, OfflinePeer};
    use strata_core::v5::session::{Role as SessionRole, Route, Session};
    use strata_core::v5::signal::{Candidates, PendingOffer, StreamMode, StreamProfile};

    let host_id = HostIdentity::generate();
    let ctrl_id = HostIdentity::generate();
    let group = GroupSecret::generate();

    let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let host_addr = host_sock.local_addr().unwrap();
    let ctrl_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());

    let profile = StreamProfile {
        codec: "hevc".into(),
        width: 1280,
        height: 720,
        fps: 60,
        bitrate_kbps: 4000,
        hdr: false,
        true_color_444: false,
        full_range_sdr: false,
        audio_enabled: false,
        hardware_cursor: false,
        scene_preset: "balanced".into(),
        mode: StreamMode::Headless,
    };
    let pending = PendingOffer::new(
        &ctrl_id,
        "ctrl".into(),
        NatProfile {
            mapping: Mapping::Cone,
            port_stride: None,
        },
        Candidates::default(),
        profile.clone(),
    )
    .unwrap();
    let sid = pending.offer().session_id;
    let to_host = OfflinePeer {
        local_id: "ctrl",
        peer_id: "host",
        pinned_peer: host_id.public_bytes(),
    };
    let to_ctrl = OfflinePeer {
        local_id: "host",
        peer_id: "ctrl",
        pinned_peer: ctrl_id.public_bytes(),
    };

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let (ctrl_est, host_est) = tokio::join!(
        connect_offline(
            &ctrl_sock,
            host_addr,
            &to_host,
            pending,
            strata_core::v5::lan::ControllerAuth::Group(&group),
            deadline,
        ),
        accept_offline(
            &host_sock,
            &to_ctrl,
            &host_id,
            HostAuth::Group(&group),
            profile,
            NatProfile {
                mapping: Mapping::Cone,
                port_stride: None,
            },
            deadline,
        ),
    );
    let ctrl_est = ctrl_est.unwrap();
    let mut host_session = host_est.unwrap().session;
    host_session.set_route(Route::Lan);

    // Host drops the first UdpPing (t=0ms), sends a forged/unauthenticated packet,
    // and only echoes the second UdpPing (sent at t=180ms).
    let host_task = tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        let mut ping_count = 0usize;
        while let Ok((n, from)) = host_sock.recv_from(&mut buf).await {
            if let Ok(Received::Realtime(UdpChannel::UdpPing, challenge)) =
                host_session.receive(&buf[..n])
            {
                ping_count += 1;
                if ping_count == 1 {
                    continue;
                }
                let _ = host_sock.send_to(b"forged-unauthenticated-pong", from).await;
                let pong = host_session.reply_heartbeat(&challenge).unwrap();
                let _ = host_sock.send_to(&pong, from).await;
                break;
            }
        }
    });

    let mut est = EstablishedSession {
        session: ctrl_est.session,
        peer_addresses: vec![host_addr],
        transport: ActiveTransport::Offline {
            udp: ctrl_sock,
            remote: host_addr,
            is_usb: false,
            buf: vec![0u8; 2048],
        },
        session_id: sid,
        upgrade_rx: None,
        _upgrade_job: None,
        _hub_guard: None,
    };

    let started = std::time::Instant::now();
    let ok = try_network_roam(&mut est, &ConnectOptions::default(), &GroupContextSnapshot::default())
        .await
        .unwrap();
    host_task.await.unwrap();
    assert!(ok, "try_network_roam should recover via second probe at 180ms");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(160) && elapsed < Duration::from_millis(600),
        "unexpected roam timing: {elapsed:?}"
    );
    let _ = SessionRole::Host;
    let _ = Session::new;
}

#[tokio::test]
async fn v5_0_5_network_changed_sends_hub_reconnect_and_supports_disconnect() {
    use crate::session_runner::run_v5_session;
    use strata_core::hub::HubCommand;

    let host_id = HostIdentity::generate();
    let ctrl_id = HostIdentity::generate();
    let group = GroupSecret::generate();
    let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let host_addr = host_sock.local_addr().unwrap();

    let host_id_clone = host_id.clone();
    let ctrl_id_clone = ctrl_id.clone();
    let group_clone = GroupSecret::from_code(&group.code()).unwrap();
    let host_task = tokio::spawn(async move {
        let to_ctrl = OfflinePeer {
            local_id: "host-net",
            peer_id: "ctrl-net",
            pinned_peer: ctrl_id_clone.public_bytes(),
        };
        let profile = strata_core::v5::signal::StreamProfile {
            codec: "hevc".into(),
            width: 1280,
            height: 720,
            fps: 60,
            bitrate_kbps: 4000,
            hdr: false,
            true_color_444: false,
            full_range_sdr: false,
            audio_enabled: false,
            hardware_cursor: false,
            scene_preset: "balanced".into(),
            mode: strata_core::v5::signal::StreamMode::Headless,
        };
        let _ = accept_offline(
            &host_sock,
            &to_ctrl,
            &host_id_clone,
            HostAuth::Group(&group_clone),
            profile,
            NatProfile {
                mapping: Mapping::Cone,
                port_stride: None,
            },
            tokio::time::Instant::now() + Duration::from_secs(3),
        )
        .await;
        // Intentionally stop answering UDP pings so try_network_roam fails and triggers WAN rebuild.
    });

    let (hub_cmd_tx, mut hub_cmd_rx) = mpsc::channel(8);
    let (hub_signal_tx, _) = broadcast::channel(8);
    // Unused listener immediately drops accepted sockets so recover_with_backoff fails fast if reached.
    let dead_ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_ws_url = format!("http://{}", dead_ws.local_addr().unwrap());
    drop(dead_ws);

    let group_ctx = GroupContextSnapshot {
        group_code: group.code().to_string(),
        worker_url: dead_ws_url,
        mqtt_url: String::new(),
        local_device_id: "ctrl-net".into(),
        identity: Some(ctrl_id),
        pinned_peer: Some(host_id.public_bytes()),
        offline: None,
        hub_cmd_tx: Some(hub_cmd_tx),
        hub_signal_tx: Some(hub_signal_tx),
    };
    let opts = ConnectOptions {
        mode: "auto".into(),
        stream_mode: "headless".into(),
        peer_id: "host-net".into(),
        local_device_id: "ctrl-net".into(),
        group_code: group.code().to_string(),
        lan_peer: Some(LanPeerInput {
            device_id: "host-net".into(),
            lan_ips: vec![host_addr.ip().to_string()],
            media_port: host_addr.port(),
            ed25519_hex: Some(hex::encode(host_id.public_bytes())),
            ..Default::default()
        }),
        ..Default::default()
    };

    let cap = Arc::new(CapturedEvents::default());
    let (cbs, ctx) = cap.callbacks();
    let sink = CallbackSink::new(cbs.into(), ctx, Arc::new(AtomicBool::new(true)));
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let session_task = tokio::spawn(run_v5_session(opts, group_ctx, cmd_rx, sink));

    tokio::time::timeout(Duration::from_secs(3), async {
        while !cap
            .json_events(EVENT_STATE)
            .iter()
            .any(|s| s["state"] == "connected_lan")
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    host_task.await.unwrap();

    cmd_tx.send(SessionCommand::NetworkChanged).await.unwrap();
    let hub_cmd = tokio::time::timeout(Duration::from_secs(2), hub_cmd_rx.recv())
        .await
        .expect("timed out waiting for HubCommand::Reconnect")
        .expect("hub_cmd_rx closed");
    assert!(
        matches!(hub_cmd, HubCommand::Reconnect),
        "expected HubCommand::Reconnect on NetworkChanged fallback, got {hub_cmd:?}"
    );

    cmd_tx.send(SessionCommand::Disconnect).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), session_task)
        .await
        .expect("Disconnect must abort NetworkChanged recovery immediately")
        .unwrap();
    assert!(cap
        .json_events(EVENT_STATE)
        .iter()
        .any(|s| s["state"] == "disconnected"));
}

#[test]
fn v5_1_0_hub_disconnect_clears_online_devices_and_emits_hub_status_events() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let secret = GroupSecret::generate();
    let host_id = HostIdentity::generate();
    let host_device_id = "host-offline-1";
    let host_card = GroupCardPayload {
        name: "OfflineCheckPC".into(),
        os: "Windows".into(),
        gpu: "RTX 4070".into(),
        resolution: "1920x1080".into(),
        fingerprint: host_id.fingerprint(),
        device_code: Some("111222333".into()),
        identity_pub_b64: Some(base64::engine::general_purpose::STANDARD.encode(host_id.public_bytes())),
        mac: None,
        allow_direct: true,
    };
    let card_cipher = secret
        .seal(&EnvelopeContext::Card { device: host_device_id }, &host_card)
        .unwrap();

    let (ws_url, server_task) = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let cards_msg = json!({
                "type": "cards",
                "cards": [{
                    "device_id": host_device_id,
                    "ciphertext": card_cipher,
                    "updated_at": 1000,
                    "online": true,
                }]
            });
            ws.send(Message::Text(cards_msg.to_string())).await.unwrap();
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = ws.close(None).await;
            drop(ws);
        });
        (url, srv)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let cfg = CString::new(
        json!({
            "group_code": secret.code().as_str(),
            "worker": ws_url,
            "local_device_id": "ctrl-offline-1",
        })
        .to_string(),
    )
    .unwrap();
    let grp = strata_group_start(cfg.as_ptr(), cbs, ctx);
    assert!(!grp.is_null());

    // Wait for initial online device snapshot
    for _ in 0..40 {
        if cap.json_events(EVENT_DEVICES).iter().any(|snap| {
            snap.as_array()
                .is_some_and(|a| a.iter().any(|d| d["device_id"] == host_device_id && d["online"] == true))
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    rt.block_on(server_task).unwrap();
    for _ in 0..40 {
        let hub_evs = cap.json_events(EVENT_HUB_STATUS);
        let dev_snaps = cap.json_events(EVENT_DEVICES);
        let has_disconnected = hub_evs.iter().any(|e| e["state"] == "disconnected");
        let last_offline = dev_snaps.last().is_some_and(|snap| {
            snap.as_array()
                .is_some_and(|a| a.iter().any(|d| d["device_id"] == host_device_id && d["online"] == false))
        });
        if has_disconnected && last_offline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let hub_evs = cap.json_events(EVENT_HUB_STATUS);
    assert!(hub_evs.iter().any(|e| e["state"] == "connecting" && e["mode"] == "custom_worker"));
    assert!(hub_evs.iter().any(|e| e["state"] == "connected" && e["detail"].is_null()));
    assert!(hub_evs.iter().any(|e| {
        e["state"] == "disconnected"
            && e["detail"]
                .as_str()
                .is_some_and(|d| d.contains("信令连接已断开"))
    }));

    let last_devs = cap.json_events(EVENT_DEVICES).pop().unwrap();
    let peer = last_devs
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == host_device_id)
        .unwrap();
    assert_eq!(peer["online"], false, "group disconnect must clear online flag");

    strata_group_destroy(grp);

    // Invalid Worker URL immediately emits EVENT_HUB_STATUS with state = "error"
    let bad_cap = CapturedEvents::default();
    let (bad_cbs, bad_ctx) = bad_cap.callbacks();
    let bad_cfg = CString::new(
        json!({
            "group_code": secret.code().as_str(),
            "worker": "http://example.org/invalid",
            "local_device_id": "ctrl-bad-worker",
        })
        .to_string(),
    )
    .unwrap();
    let bad_grp = strata_group_start(bad_cfg.as_ptr(), bad_cbs, bad_ctx);
    assert!(!bad_grp.is_null());
    let bad_evs = bad_cap.json_events(EVENT_HUB_STATUS);
    assert!(
        bad_evs.iter().any(|e| e["state"] == "error" && e["detail"].is_string()),
        "expected error EVENT_HUB_STATUS for invalid worker URL, got {bad_evs:?}"
    );
    strata_group_destroy(bad_grp);
}

#[test]
fn v5_1_0_strata_test_worker_emits_event_worker_test() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (ws_url, server_task) = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"type":"cards","cards":[]}"#.into()))
                .await
                .unwrap();
            let _ = ws.next().await;
        });
        (url, srv)
    });

    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let worker_c = CString::new(ws_url.clone()).unwrap();
    assert!(strata_test_worker(worker_c.as_ptr(), cbs, ctx));

    rt.block_on(server_task).unwrap();
    for _ in 0..40 {
        if !cap.json_events(EVENT_WORKER_TEST).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let results = cap.json_events(EVENT_WORKER_TEST);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[0]["mode"], "custom_worker");
    assert_eq!(results[0]["worker"], ws_url.trim_end_matches('/'));
    assert!(results[0]["rtt_ms"].as_f64().is_some());
    assert!(results[0]["message"].as_str().unwrap().contains("连通正常"));

    // Invalid URL reports ok = false on EVENT_WORKER_TEST
    let err_cap = CapturedEvents::default();
    let (err_cbs, err_ctx) = err_cap.callbacks();
    let bad_c = CString::new("http://bad-demo.workers.dev").unwrap();
    assert!(strata_test_worker(bad_c.as_ptr(), err_cbs, err_ctx));
    for _ in 0..40 {
        if !err_cap.json_events(EVENT_WORKER_TEST).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let err_res = err_cap.json_events(EVENT_WORKER_TEST);
    assert_eq!(err_res.len(), 1);
    assert_eq!(err_res[0]["ok"], false);
    assert!(err_res[0]["rtt_ms"].is_null());
    assert!(err_res[0]["message"]
        .as_str()
        .unwrap()
        .contains("国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名"));
}

#[test]
fn v5_1_1_audio_reorder_buffer_orders_conceals_losses_and_resets() {
    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();
    let sink = CallbackSink::new(cbs.into(), ctx, Arc::new(AtomicBool::new(true)));
    let mut buf = AudioReorderBuffer::new();
    let t0 = std::time::Instant::now();

    // 1. In-order emits immediately (0ms added latency)
    buf.push(0, vec![10], t0, &sink);
    buf.push(1, vec![11], t0, &sink);
    assert_eq!(*cap.audios.lock().unwrap(), vec![vec![10], vec![11]]);

    // 2. Out-of-order: seq 3 arrives before seq 2; wait up to 16ms, then emit [2, 3]
    buf.push(3, vec![13], t0, &sink);
    assert!(buf.has_pending());
    assert_eq!(cap.audios.lock().unwrap().len(), 2);
    buf.push(2, vec![12], t0 + Duration::from_millis(4), &sink);
    assert!(!buf.has_pending());
    assert_eq!(
        *cap.audios.lock().unwrap(),
        vec![vec![10], vec![11], vec![12], vec![13]]
    );

    // 3. Confirmed loss after 16ms emits empty PLC `&[]` (capped at 4 slots) and drains tail
    let t1 = t0 + Duration::from_millis(20);
    buf.push(10, vec![20], t1, &sink); // expected=4, gap=6 -> capped at 4 PLC slots after 16ms
    buf.push(11, vec![21], t1 + Duration::from_millis(2), &sink);
    buf.flush_timeout(t1 + Duration::from_millis(10), &sink);
    assert!(buf.has_pending(), "must wait at least 16ms before declaring loss");
    buf.flush_timeout(t1 + Duration::from_millis(16), &sink);
    assert!(!buf.has_pending());
    assert_eq!(
        *cap.audios.lock().unwrap(),
        vec![
            vec![10],
            vec![11],
            vec![12],
            vec![13],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![20],
            vec![21],
        ]
    );

    // 4. Reset re-anchors sequence on reconnect / route rebuild
    buf.push(13, vec![23], t1 + Duration::from_millis(20), &sink);
    assert!(buf.has_pending());
    buf.reset();
    assert!(!buf.has_pending());
    buf.push(0, vec![99], t1 + Duration::from_millis(25), &sink);
    assert_eq!(cap.audios.lock().unwrap().last().unwrap(), &vec![99]);
}

#[test]
fn v5_1_1_gamepad_haptics_emits_event_9_over_ffi() {
    let cap = CapturedEvents::default();
    let (cbs, ctx) = cap.callbacks();

    let host_id = HostIdentity::generate();
    let host_pub_hex = hex::encode(host_id.public_bytes());
    let ctrl_id = HostIdentity::generate();
    let ctrl_seed_b64 = base64::engine::general_purpose::STANDARD.encode(ctrl_id.seed_bytes());
    let secret = GroupSecret::generate();
    let secret_code = secret.code().to_string();
    let rt = tokio::runtime::Runtime::new().unwrap();

    let (port, host_task) = rt.block_on(async move {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let host_task = tokio::spawn(async move {
            let peer = OfflinePeer {
                local_id: "win-haptics",
                peer_id: "ctrl-haptics",
                pinned_peer: ctrl_id.public_bytes(),
            };
            let profile = crate::session_runner::build_stream_profile(&ConnectOptions::default());
            let mut host = accept_offline(
                &udp,
                &peer,
                &host_id,
                HostAuth::Group(&secret),
                profile,
                NatProfile {
                    mapping: Mapping::Cone,
                    port_stride: None,
                },
                tokio::time::Instant::now() + Duration::from_secs(15),
            )
            .await
            .unwrap();
            let hp = host
                .session
                .send_realtime(UdpChannel::GamepadHaptics, &[210, 85])
                .unwrap();
            udp.send_to(&hp, host.remote_addr).await.unwrap();

            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut buf = [0u8; 2048];
            while std::time::Instant::now() < deadline {
                if let Ok(Ok((n, _from))) =
                    tokio::time::timeout(Duration::from_millis(20), udp.recv_from(&mut buf)).await
                {
                    let _ = host.session.receive(&buf[..n]);
                }
                if let Ok(out) = host.session.poll_runtime(std::time::Instant::now(), 1200, 1200) {
                    for dg in out.datagrams {
                        let _ = udp.send_to(&dg.bytes, host.remote_addr).await;
                    }
                }
            }
        });
        (port, host_task)
    });

    let group_cfg = CString::new(
        json!({
            "group_code": "",
            "device_id": "ctrl-haptics",
            "ed25519_seed_b64": ctrl_seed_b64,
        })
        .to_string(),
    )
    .unwrap();
    let group = strata_group_start(group_cfg.as_ptr(), cbs, ctx);
    assert!(!group.is_null());
    let peer_json = CString::new(
        json!({
            "device_id": "win-haptics",
            "host_name": "HapticsPC",
            "os": "Windows",
            "mac_addr": "AA:BB:CC:DD:EE:01",
            "lan_ips": ["127.0.0.1"],
            "media_port": port,
            "ed25519_hex": host_pub_hex,
        })
        .to_string(),
    )
    .unwrap();
    assert!(strata_group_inject_lan_peer(group, peer_json.as_ptr()));

    let opts = CString::new(
        json!({
            "mode": "lan",
            "peer_id": "win-haptics",
            "group_code": secret_code,
            "ed25519_seed_b64": ctrl_seed_b64,
            "local_device_id": "ctrl-haptics",
        })
        .to_string(),
    )
    .unwrap();
    let rtc = strata_rtc_connect_v5(group, opts.as_ptr(), cbs, ctx);
    assert!(!rtc.is_null());

    for _ in 0..80 {
        if !cap.json_events(EVENT_GAMEPAD_HAPTICS).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let haptics = cap.json_events(EVENT_GAMEPAD_HAPTICS);
    assert!(!haptics.is_empty(), "expected EVENT_GAMEPAD_HAPTICS event");
    assert_eq!(haptics[0]["large_motor"], 210);
    assert_eq!(haptics[0]["small_motor"], 85);

    strata_rtc_disconnect(rtc);
    strata_rtc_destroy(rtc);
    strata_group_destroy(group);
    let _ = rt.block_on(host_task);
}
