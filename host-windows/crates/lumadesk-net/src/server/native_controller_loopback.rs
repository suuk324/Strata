use std::io::Write;
use std::path::{Path, PathBuf};

use super::*;
use tokio::net::UdpSocket;

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
const BENCHMARK_WIDTH: u32 = 1920;
const BENCHMARK_HEIGHT: u32 = 1080;
const BENCHMARK_FPS: u32 = 60;

pub(super) struct SyntheticDesktop {
    media: SyntheticMedia,
    sessions: Mutex<Vec<u32>>,
    pub(super) input: Option<mpsc::UnboundedSender<Vec<InputEvent>>>,
}

enum SyntheticMedia {
    Still(lumadesk_encode::EncodedFrame, String),
    Sustained(Arc<SustainedVideo>),
}

struct SustainedVideo {
    clip: Option<Vec<(bool, Vec<u8>)>>,
    seconds: u32,
    profile: PathBuf,
    omit_interval: Option<u32>,
    omit_keyframe: Option<u32>,
}

impl SyntheticDesktop {
    pub(super) async fn send(
        &self,
        host: &HostServer,
        session: &Arc<ActiveSession>,
        socket: &Arc<DualUdpSocket>,
        request: &StartStreamRequest,
    ) {
        assert_eq!(request.codec, "h264");
        assert!(request.sdr_420_only, "the controller must request a decodable color format");
        assert_eq!(
            host.store.settings().allow_input_control,
            self.input.is_some()
        );
        let address = *session.client_addr.lock().unwrap();
        assert!(address.ip().is_loopback() && !session.via_turn);
        let (width, height, fps, encoder_name) = match &self.media {
            SyntheticMedia::Still(_, encoder) => (WIDTH, HEIGHT, 30, encoder.clone()),
            SyntheticMedia::Sustained(video) => {
                assert!(!host.store.settings().allow_input_control);
                assert_eq!(
                    (request.width, request.height, request.fps),
                    (BENCHMARK_WIDTH, BENCHMARK_HEIGHT, BENCHMARK_FPS)
                );
                (
                    BENCHMARK_WIDTH,
                    BENCHMARK_HEIGHT,
                    BENCHMARK_FPS,
                    if video.clip.is_some() {
                        "x264 synthetic clip"
                    } else {
                        "Live synthetic frames"
                    }
                    .into(),
                )
            }
        };
        let response = StreamStartedResponse {
            width,
            height,
            fps,
            codec: "h264".into(),
            audio_codec: "none".into(),
            sample_rate: 0,
            channels: 0,
            encoder_name,
            full_range: true,
            hdr10: false,
            yuv444: false,
            native_width: width,
            native_height: height,
            first_video_frame_id: None,
            desktop_hdr_enabled: None,
            capture_hwnd: None,
        };
        let payload = encode_control_payload(ControlMsgType::StreamStarted, &response).unwrap();
        session.arq_control.lock().unwrap().queue_message(&payload);
        flush_active_arq(session, socket, &host.turn_mgr).await;
        self.sessions.lock().unwrap().push(session.session_id);
        let (frame, encoder) = match &self.media {
            SyntheticMedia::Still(frame, encoder) => (frame, encoder),
            SyntheticMedia::Sustained(video) => {
                let video = video.clone();
                let socket = socket.v4.clone();
                let session = Arc::downgrade(session);
                let runtime = tokio::runtime::Handle::current();
                tokio::task::spawn_blocking(move || {
                    runtime.block_on(video.send(socket, session, address))
                });
                return;
            }
        };
        let shards = packetize_video_frame(
            1,
            frame.timestamp_us,
            VideoCodecId::H264,
            true,
            VIDEO_FLAG_FULL_RANGE,
            &frame.data,
            true,
            0.01,
        )
        .unwrap();
        assert!(shards.iter().filter(|shard| !shard.is_parity()).count() > 1);
        assert!(shards.iter().any(|shard| shard.is_parity()));
        assert!(!shards[0].is_parity());
        println!(
            "{} created {} video shards; omitting the first data shard",
            encoder,
            shards.len()
        );
        for shard in shards.into_iter().skip(1) {
            let packet = seal_udp_packet(
                &session.cipher,
                DIRECTION_S2C,
                session.session_id,
                UdpChannel::Video,
                session.tx_seq.next(UdpChannel::Video),
                &shard.encode(),
            )
            .unwrap();
            send_udp_or_turn(socket, &host.turn_mgr, address, false, &packet).await;
        }
    }
}

#[tokio::test]
#[ignore = "driven by tests/windows_native_controller_e2e.py with a private profile"]
async fn paired_native_controller_server() {
    let profile = PathBuf::from(std::env::var_os("STRATA_NATIVE_FIXTURE_DIR").unwrap());
    assert_eq!(
        std::env::var_os("APPDATA").as_deref(),
        Some(profile.as_os_str())
    );
    assert!(profile.is_absolute() && profile.is_dir());
    assert!(!profile.join("Strata/saved_audio_device.txt").exists());
    assert!(!profile.join("Strata/saved_mic_device.txt").exists());
    let store = HostStateStore::load_or_create(profile.join("host.json"));
    store.set_host_name("Strata Loopback Fixture".into());
    let inspect_input = std::env::var_os("STRATA_NATIVE_INPUT_FIXTURE").is_some();
    let benchmark = std::env::var("STRATA_NATIVE_BENCHMARK_SECONDS")
        .ok()
        .map(|value| value.parse::<u32>().unwrap());
    assert!(benchmark.is_none_or(|seconds| (1..=600).contains(&seconds)));
    assert!(benchmark.is_none() || !inspect_input);
    let (events, mut observed) = mpsc::unbounded_channel();
    let mut input_log =
        inspect_input.then(|| std::fs::File::create(profile.join("input.jsonl")).unwrap());
    let mut settings = store.settings();
    settings.allow_input_control = inspect_input;
    settings.allow_clipboard = false;
    settings.allow_file_transfer = false;
    settings.allow_terminal = false;
    settings.lock_on_disconnect = false;
    settings.audio_enabled = false;
    settings.mic_passthrough = false;
    settings.turn_mode = "off".into();
    store.update_settings(settings);
    let media = if let Some(seconds) = benchmark {
        SyntheticMedia::Sustained(Arc::new(SustainedVideo::load(&profile, seconds)))
    } else {
        let (frame, encoder) =
            super::loopback_tests::synthetic_h264_keyframe(WIDTH as usize, HEIGHT as usize);
        SyntheticMedia::Still(frame, encoder)
    };
    let mut server = HostServer::new(store.clone());
    server.native_controller_fixture = Some(SyntheticDesktop {
        media,
        sessions: Mutex::new(Vec::new()),
        input: inspect_input.then_some(events),
    });
    let server = Arc::new(server);
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let address = udp.local_addr().unwrap();
    let socket = DualUdpSocket::from_v4(udp);
    let (stun_tx, _stun_rx) = mpsc::channel(1);
    let (turn_tx, _turn_rx) = mpsc::channel(1);
    let run = {
        let server = server.clone();
        tokio::spawn(async move {
            server
                .run_udp_loop(socket, stun_tx, Arc::default(), turn_tx, mpsc::channel(1).1)
                .await
        })
    };

    let pin = store.state().pin;
    write_invitation(
        &profile,
        serde_json::json!({
            "address": address.to_string(),
            "fingerprint": store.identity().fingerprint(),
            "name": store.state().host_name,
            "pin": pin,
        }),
    );

    tokio::time::timeout(
        Duration::from_secs(90 + u64::from(benchmark.unwrap_or(0))),
        async {
            let mut pin_rotated = false;
            let mut input_revoked = false;
            loop {
                assert!(
                    !run.is_finished(),
                    "isolated host stopped before the viewer"
                );
                if let Some(log) = input_log.as_mut() {
                    while let Ok(batch) = observed.try_recv() {
                        serde_json::to_writer(&mut *log, &batch).unwrap();
                        writeln!(log).unwrap();
                    }
                    if !input_revoked && profile.join("revoke-input").exists() {
                        let mut settings = store.settings();
                        settings.allow_input_control = false;
                        store.update_settings(settings);
                        server.notify_host_state_changed();
                        input_revoked = true;
                    }
                } else if benchmark.is_none() && !pin_rotated && profile.join("rotate-pin").exists()
                {
                    while store.refresh_pin() == pin {}
                    pin_rotated = true;
                    std::fs::write(profile.join("pin-rotated"), []).unwrap();
                }
                if profile.join("viewer-finished").exists() {
                    assert_eq!(input_revoked, inspect_input);
                    assert_eq!(pin_rotated, !inspect_input && benchmark.is_none());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        },
    )
    .await
    .expect("native viewer did not finish");
    let sessions = server
        .native_controller_fixture
        .as_ref()
        .unwrap()
        .sessions
        .lock()
        .unwrap();
    if benchmark.is_some() {
        assert_eq!(sessions.len(), 1);
        assert!(profile.join("host-timing.json").is_file());
    } else if inspect_input {
        assert_eq!(sessions.len(), 1);
        println!(
            "PASS fixture routed input to the test probe, then revoked the isolated permission"
        );
    } else {
        assert_eq!(
            sessions.len(),
            2,
            "pairing and saved-token reconnect must both start the stream"
        );
        assert_ne!(sessions[0], sessions[1]);
        println!(
            "PASS fixture authenticated two distinct sessions after its original PIN was rotated"
        );
    }
    drop(sessions);
    assert!(!store.telemetry().connected);
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
}

impl SustainedVideo {
    fn load(profile: &Path, seconds: u32) -> Self {
        let omit_interval = std::env::var("STRATA_NATIVE_BENCHMARK_OMIT_INTERVAL")
            .ok()
            .map(|value| value.parse::<u32>().unwrap());
        assert!(omit_interval.is_none_or(|interval| interval > 0));
        let omit_keyframe = std::env::var("STRATA_NATIVE_BENCHMARK_OMIT_KEYFRAME")
            .ok()
            .map(|value| value.parse::<u32>().unwrap());
        let clip = if std::env::var_os("STRATA_NATIVE_BENCHMARK_LIVE_ENCODER").is_some() {
            assert!(omit_keyframe.is_some());
            None
        } else {
            Some(Self::load_clip(profile))
        };
        if let Some(frame_number) = omit_keyframe {
            assert!((2..=seconds * BENCHMARK_FPS).contains(&frame_number));
            if let Some(clip) = &clip {
                assert!(clip[(frame_number - 1) as usize % clip.len()].0);
            }
        }
        Self {
            clip,
            seconds,
            profile: profile.to_owned(),
            omit_interval,
            omit_keyframe,
        }
    }

    fn load_clip(profile: &Path) -> Vec<(bool, Vec<u8>)> {
        let bytes = std::fs::read(profile.join("clip.bin")).unwrap();
        let mut clip = Vec::new();
        let mut cursor = bytes.as_slice();
        while !cursor.is_empty() {
            let (header, rest) = cursor.split_at(5);
            assert!(header[0] <= 1);
            let size = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
            assert!(size > 0 && size < 3 * 1024 * 1024);
            let (frame, remaining) = rest.split_at(size);
            clip.push((header[0] == 1, frame.to_vec()));
            cursor = remaining;
        }
        assert_eq!(clip.len(), (2 * BENCHMARK_FPS) as usize);
        assert!(clip[0].0);
        clip
    }

    async fn send(
        &self,
        socket: Arc<UdpSocket>,
        session: std::sync::Weak<ActiveSession>,
        address: SocketAddr,
    ) {
        let mut live = self.clip.is_none().then(LiveVideoEncoder::new);
        let period = Duration::from_secs(1) / BENCHMARK_FPS;
        let mut timer = tokio::time::interval(period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut elapsed_us = Vec::new();
        let started = Instant::now();
        let mut payload_bytes = 0;
        let mut datagram_bytes = 0;
        let mut omitted = 0;
        let mut omitted_keyframe = None;
        let mut keyframe_requests = Vec::new();
        let mut keyframe_request_observed_us = Vec::new();
        let mut keyframes_sent_us = Vec::new();
        let mut encoded_keyframes = Vec::new();
        let mut sent_frame_slots = Vec::new();
        for index in 0..self.seconds * BENCHMARK_FPS {
            timer.tick().await;
            let Some(session) = session.upgrade() else {
                return;
            };
            let request = session.keyframe_requested.swap(false, Ordering::Relaxed);
            if request {
                keyframe_requests.push(index + 1);
                keyframe_request_observed_us.push((index + 1, started.elapsed().as_micros()));
            }
            let timestamp = u64::from(index) * 1_000_000 / u64::from(BENCHMARK_FPS);
            let encoded;
            let frames: Vec<(bool, u64, &[u8])> = if let Some(live) = &mut live {
                encoded = live.encode(
                    index,
                    timestamp,
                    request || self.omit_keyframe == Some(index + 1),
                );
                encoded
                    .iter()
                    .map(|frame| (frame.is_keyframe, frame.timestamp_us, frame.data.as_slice()))
                    .collect()
            } else {
                let clip = self.clip.as_ref().unwrap();
                let (key, frame) = &clip[index as usize % clip.len()];
                vec![(*key, timestamp, frame)]
            };
            for (key, timestamp, frame) in frames {
                let slot =
                    ((timestamp * u64::from(BENCHMARK_FPS) + 500_000) / 1_000_000) as u32 + 1;
                if key {
                    encoded_keyframes.push(slot);
                }
                if self.omit_keyframe == Some(slot) {
                    assert!(key, "the nominated slot must contain a keyframe");
                    omitted_keyframe = Some(slot);
                    continue;
                }
                let shards = packetize_video_frame(
                    slot,
                    timestamp,
                    VideoCodecId::H264,
                    key,
                    VIDEO_FLAG_FULL_RANGE,
                    frame,
                    true,
                    0.0,
                )
                .unwrap();
                let omit = self
                    .omit_interval
                    .is_some_and(|interval| slot % interval == 0);
                if omit {
                    assert!(!shards[0].is_parity() && shards.iter().any(|shard| shard.is_parity()));
                    omitted += 1;
                }
                for shard in shards.into_iter().skip(usize::from(omit)) {
                    let encoded = shard.encode();
                    let packet = seal_udp_packet(
                        &session.cipher,
                        DIRECTION_S2C,
                        session.session_id,
                        UdpChannel::Video,
                        session.tx_seq.next(UdpChannel::Video),
                        &encoded,
                    )
                    .unwrap();
                    let sent = socket.send_to(&packet, address).await.unwrap();
                    assert_eq!(sent, packet.len());
                    datagram_bytes += sent;
                }
                payload_bytes += frame.len();
                sent_frame_slots.push(slot);
                if key {
                    keyframes_sent_us.push((slot, started.elapsed().as_micros()));
                }
            }
            elapsed_us.push(started.elapsed().as_micros());
        }
        std::fs::write(
            self.profile.join("host-timing.new"),
            serde_json::json!({
                "payload_bytes": payload_bytes,
                "datagram_bytes": datagram_bytes,
                "omitted_data_shards": omitted,
                "omitted_keyframe": omitted_keyframe,
                "keyframe_request_slots": keyframe_requests,
                "keyframe_request_observed_us": keyframe_request_observed_us,
                "keyframes_sent_us": keyframes_sent_us,
                "encoded_keyframe_slots": encoded_keyframes,
                "sent_frame_slots": sent_frame_slots,
                "encoder": live.as_ref().map(|source| source.encoder.encoder_name.as_str()).unwrap_or("x264 synthetic clip"),
                "sent_at_us": elapsed_us,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::rename(
            self.profile.join("host-timing.new"),
            self.profile.join("host-timing.json"),
        )
        .unwrap();
    }
}

struct LiveVideoEncoder {
    encoder: VideoEncoder,
    nv12: Vec<u8>,
    last_block: usize,
}

impl LiveVideoEncoder {
    fn new() -> Self {
        let encoder = VideoEncoder::new(
            EncoderConfig {
                codec: VideoCodecId::H264,
                src_width: BENCHMARK_WIDTH,
                src_height: BENCHMARK_HEIGHT,
                out_width: BENCHMARK_WIDTH,
                out_height: BENCHMARK_HEIGHT,
                fps: BENCHMARK_FPS,
                bitrate_kbps: 12_000,
                full_range: true,
                hdr10: false,
                yuv444: false,
            },
            None,
            None,
        )
        .unwrap();
        let luma_len = (BENCHMARK_WIDTH * BENCHMARK_HEIGHT) as usize;
        let mut nv12 = vec![128; luma_len * 3 / 2];
        nv12[..luma_len].fill(48);
        encoder.force_keyframe();
        Self {
            encoder,
            nv12,
            last_block: 0,
        }
    }

    fn encode(
        &mut self,
        index: u32,
        timestamp: u64,
        force: bool,
    ) -> Vec<lumadesk_encode::EncodedFrame> {
        if force {
            self.encoder.force_keyframe();
        }
        let width = BENCHMARK_WIDTH as usize;
        let left = index as usize * 12 % (width - 128);
        for row in 420..548 {
            let offset = row * width;
            self.nv12[offset + self.last_block..offset + self.last_block + 128].fill(48);
            self.nv12[offset + left..offset + left + 128].fill(200);
        }
        self.last_block = left;
        self.encoder.encode_nv12(&self.nv12, timestamp).unwrap()
    }
}

#[tokio::test]
#[ignore = "driven by tests/windows_mobile_stop_e2e.py with a private profile"]
async fn paired_native_mobile_stop_server() {
    use lumadesk_proto::assist::{AssistEvent, AssistHost};
    use lumadesk_proto::crypto::HostIdentity;

    let profile = PathBuf::from(std::env::var_os("STRATA_NATIVE_FIXTURE_DIR").unwrap());
    assert!(profile.is_absolute() && profile.is_dir());
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut host = AssistHost::new(
        HostIdentity::generate(),
        "Strata Mobile Fixture".into(),
        false,
        Instant::now(),
    );
    let (frame, _) =
        super::loopback_tests::synthetic_h264_keyframe(WIDTH as usize, HEIGHT as usize);
    host.set_video_size(WIDTH, HEIGHT).unwrap();
    write_invitation(
        &profile,
        serde_json::json!({
            "address": udp.local_addr().unwrap().to_string(),
            "fingerprint": host.fingerprint(),
            "pin": host.pin(),
        }),
    );

    let mut request = None;
    let mut frame_sent = false;
    let mut buffer = [0; 4096];
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let now = Instant::now();
            let (packets, events) = tokio::select! {
                received = udp.recv_from(&mut buffer) => {
                    let (length, peer) = received.unwrap();
                    assert!(peer.ip().is_loopback());
                    host.receive(peer, &buffer[..length], now).unwrap()
                }
                _ = tick.tick() => host.tick(now).unwrap(),
            };
            send_assist_packets(&udp, packets).await;
            for event in events {
                match event {
                    AssistEvent::Request { session_id, .. } => request = Some(session_id),
                    AssistEvent::Keyframe if !frame_sent => {
                        let frame = host
                            .video(1, frame.timestamp_us, true, &frame.data)
                            .unwrap();
                        assert!(!frame.is_empty());
                        println!(
                            "Sending the first mobile keyframe in {} shards",
                            frame.len()
                        );
                        send_assist_packets(&udp, frame).await;
                        frame_sent = true;
                    }
                    AssistEvent::Input(_) => panic!("read-only mobile fixture received input"),
                    _ => {}
                }
            }
            if profile.join("allow-view").exists() {
                if let Some(id) = request.take() {
                    send_assist_packets(&udp, host.approve(id, false, now).unwrap().unwrap()).await;
                    println!("Approved the viewer in read-only mode");
                }
            }
            if profile.join("stop-share").exists() {
                assert!(frame_sent);
                host.set_video_size(HEIGHT, WIDTH).unwrap();
                let (dropped, _) = host.tick(now).unwrap();
                assert!(
                    !dropped.is_empty(),
                    "fixture must drop an ordered format update"
                );
                let stop = host.stop(now).unwrap();
                assert!(stop.len() >= 4);
                send_assist_packets(&udp, stop.into_iter().skip(1)).await;
                println!("PASS omitted the ordered format update and first owner stop notice");
                break;
            }
        }
    })
    .await
    .expect("native viewer did not stop the mobile fixture");
}

async fn send_assist_packets(
    udp: &UdpSocket,
    packets: impl IntoIterator<Item = lumadesk_proto::assist::Datagram>,
) {
    for (peer, packet) in packets {
        assert!(peer.ip().is_loopback());
        assert_eq!(udp.send_to(&packet, peer).await.unwrap(), packet.len());
    }
}

fn write_invitation(profile: &Path, state: serde_json::Value) {
    std::fs::write(profile.join("invitation.new"), state.to_string()).unwrap();
    std::fs::rename(
        profile.join("invitation.new"),
        profile.join("invitation.json"),
    )
    .unwrap();
}
