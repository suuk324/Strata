use super::*;
use crate::group_capture::CaptureFrame;
use anyhow::Context;
use lumadesk_proto::media::{AudioCodecId, AudioPacket, UdpChannel};
use strata_core::v5::{
    nat::DirectPath,
    pacer::{PacedPacket, Pacer, PacerTx, PacketClass, MAX_BURST_BYTES},
    relay::MigratingRoute,
    session::{PreparedVideo, Received, Route, V5Telemetry},
    signal::StreamProfile,
};
use tokio::sync::watch;

impl HostSession {
    pub fn new(
        server: Arc<HostServer>,
        remote: String,
        id: String,
        wire: Session,
        profile: StreamProfile,
    ) -> Result<Self> {
        Self::new_approved(server, remote, id, wire, profile, false)
    }

    pub fn new_approved(
        server: Arc<HostServer>,
        remote: String,
        id: String,
        wire: Session,
        profile: StreamProfile,
        locally_approved: bool,
    ) -> Result<Self> {
        let settings = server.store.settings();
        ensure!(
            settings.allow_remote_control
                && (!settings.require_manual_approval || locally_approved),
            "宿主策略要求手动确认或已关闭远控"
        );
        ensure!(!server.store.telemetry().connected, "宿主已有远程会话");
        let (terminal_events_tx, terminal_events_rx) = mpsc::channel(128);
        let (async_control_tx, async_control_rx) = mpsc::channel(64);
        let (clip_tx, clip_rx) = mpsc::channel(16);
        let initial_route = wire.route();
        let bitrate_limit = profile.bitrate_kbps.clamp(500, 50_000);
        let effective_bitrate = if initial_route == Route::Lan {
            bitrate_limit
        } else {
            bitrate_limit.min(12_000)
        };
        let mut initial_profile = profile.clone();
        initial_profile.bitrate_kbps = effective_bitrate;
        let capture = if profile.mode == StreamMode::Stream {
            Some(CaptureWorker::start(server.clone(), initial_profile)?)
        } else {
            None
        };
        let initial_codec = if profile.codec.eq_ignore_ascii_case("hevc") {
            Codec::H265
        } else {
            Codec::H264
        };
        let mut host = Self {
            remote,
            id,
            wire,
            server: server.clone(),
            mode: profile.mode,
            capture,
            disconnect_requested_at: None,
            cleaned: false,
            bitrate_limit,
            effective_bitrate,
            pacer_tx: None,
            current_route: initial_route,
            current_full_range: profile.full_range_sdr,
            current_hdr10: profile.hdr,
            current_yuv444: profile.true_color_444 && !profile.hdr,
            current_width: u32::from(profile.width),
            current_height: u32::from(profile.height),
            current_fps: u32::from(profile.fps),
            current_codec: initial_codec,
            last_rfi_sent: 0,
            consecutive_rfi_periods: 0,
            last_aimd_adjust: Instant::now(),
            preempt_rx: None,
            host_disconnect_rx: None,
            outbound_control: VecDeque::new(),
            mic_sequence: 0,
            mic_generation: 0,
            route_drained: false,
            locally_approved,
            clip_stop: Arc::new(AtomicBool::new(false)),
            clip_rx: Some(clip_rx),
            last_remote_clip: Arc::new(Mutex::new(String::new())),
            last_remote_img_hash: Arc::new(Mutex::new([0; 32])),
            image_clip_assembler: ImageClipboardAssembler::default(),
            file_manager: FileTransferManager::new(),
            file_download: None,
            next_download_chunk: Instant::now(),
            terminals: HashMap::new(),
            terminal_events_tx,
            terminal_events_rx,
            mic_uplink: MicUplinkController::default(),
            async_control_tx,
            async_control_rx,
            thumbnail_inflight: Arc::new(AtomicBool::new(false)),
            last_host_state_json: None,
            last_host_state_poll: Instant::now(),
        };
        spawn_clipboard_watcher(
            host.clip_stop.clone(),
            server.store.clone(),
            host.last_remote_clip.clone(),
            host.last_remote_img_hash.clone(),
            move |item| {
                let _ = clip_tx.try_send(item);
            },
        );
        host.send_typed_control("capabilities", &server.current_capabilities())?;
        host.maybe_send_host_state(&server, true)?;
        Ok(host)
    }

    pub fn attach_preempt(&mut self, rx: tokio::sync::oneshot::Receiver<String>) {
        self.preempt_rx = Some(rx);
    }

    pub async fn run(
        mut self,
        mut route: HostRoute,
        status: watch::Sender<Option<V5Telemetry>>,
        mut upgrade: watch::Receiver<Option<DirectPath>>,
    ) -> Result<()> {
        tracing::debug!(session = %self.id, peer = %self.remote, "v5 transport connected");
        let server = self.server.clone();
        let (fast_tx, mut fast_rx) = mpsc::channel::<Vec<u8>>(128);
        let (control_tx, mut control_rx) = mpsc::channel::<Vec<u8>>(128);
        let (shaped_tx, mut shaped_rx) = mpsc::channel::<Vec<u8>>(1024);
        let rate = self.effective_bitrate.clamp(500, 50_000);
        let pacer_rate = pacer_rate_kbps(route.current_route(), rate);
        let pacer = Pacer::spawn(
            route.current_route().mtu(),
            pacer_rate,
            if self.mode == StreamMode::Headless {
                pacer_rate
            } else {
                (rate / 4).max(250).min(pacer_rate)
            },
            move |packet| {
                let tx = match packet.class {
                    PacketClass::Realtime => &fast_tx,
                    PacketClass::Control => &control_tx,
                    _ => &shaped_tx,
                };
                tx.try_send(packet.bytes.clone())
                    .map_err(std::io::Error::other)
            },
        )?;
        let tx = pacer.sender();
        self.current_route = route.current_route();
        self.pacer_tx = Some(tx.clone());
        self.wire.set_route(self.current_route);
        let mut tick = tokio::time::interval(Duration::from_millis(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_received = Instant::now();
        let mut background = Instant::now();
        let mut control_waiting = VecDeque::new();
        let mut bulk_waiting = VecDeque::new();
        let mut video = self.capture.as_ref().map(|worker| worker.video.clone());
        let mut audio_rx = self.capture.as_mut().and_then(|worker| worker.audio.take());
        let mut prepare: Option<tokio::task::JoinHandle<Result<PreparedVideo>>> = None;
        let mut draining = false;
        let mut watch_upgrade = route.current_route() == Route::Relay;
        let mut preempt_rx = self.preempt_rx.take();
        let mut host_disconnect_rx = self.host_disconnect_rx.take();
        loop {
            let media_due = self.wire.next_runtime_deadline();
            tokio::select! {
                biased;
                Some(bytes) = fast_rx.recv() => { route.send(bytes).await?; }
                Some(bytes) = control_rx.recv() => {
                    if bytes.len() <= route.current_route().mtu() { route.send(bytes).await?; }
                }
                Some(bytes) = shaped_rx.recv() => {
                    let mtu = route.current_route().mtu();
                    if bytes.len() <= mtu { route.send(bytes).await?; }
                    for _ in 0..16 {
                        match shaped_rx.try_recv() {
                            Ok(extra) => {
                                if extra.len() <= mtu {
                                    route.send(extra).await?;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                host_disc = async {
                    match host_disconnect_rx.as_mut() {
                        Some(rx) => rx.await.ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    host_disconnect_rx = None;
                    if host_disc.is_some() {
                        let audio_restored = self.cleanup_resources(&server);
                        let _ = self.send_control(json!({
                            "type": "disconnected_ack",
                            "audio_restored": audio_restored,
                        }));
                        let _ = self.flush_outbound_control();
                        if let Ok(out) = self.wire.poll_runtime(Instant::now(), MAX_BURST_BYTES, 0) {
                            for packet in out.datagrams {
                                if packet.bytes.len() <= route.current_route().mtu() {
                                    let _ = route.send(packet.bytes).await;
                                }
                            }
                        }
                        if let Ok(close_pkt) = self.wire.send_realtime(UdpChannel::SessionClose, b"host_disconnect") {
                            if close_pkt.len() <= route.current_route().mtu() {
                                let _ = route.send(close_pkt).await;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        return Ok(());
                    }
                }
                reason = async {
                    match preempt_rx.as_mut() {
                        Some(rx) => rx.await.ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    preempt_rx = None;
                    if let Some(new_device_name) = reason {
                        let _ = self.send_control(json!({
                            "type": "session_taken_over",
                            "reason": format!("连接已被 {new_device_name} 接管"),
                            "taken_over_by": new_device_name,
                        }));
                        let _ = self.flush_outbound_control();
                        if let Ok(out) = self.wire.poll_runtime(Instant::now(), MAX_BURST_BYTES, 0) {
                            for packet in out.datagrams {
                                if packet.bytes.len() <= route.current_route().mtu() {
                                    let _ = route.send(packet.bytes).await;
                                }
                            }
                        }
                        if let Ok(close_pkt) = self.wire.send_realtime(UdpChannel::SessionClose, b"taken_over") {
                            if close_pkt.len() <= route.current_route().mtu() {
                                let _ = route.send(close_pkt).await;
                            }
                        }
                        let _ = self.cleanup_resources(&server);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        return Ok(());
                    }
                }
                result = upgrade.changed(), if watch_upgrade => {
                    watch_upgrade = false;
                    if result.is_ok() {
                        let path = upgrade.borrow_and_update().clone();
                        if let Some(path) = path {
                            route.switch(path);
                            draining = true;
                            self.route_drained = false;
                            self.send_control(json!({"type":"route_drain", "session_id":self.id}))?;
                            self.wire.set_route(route.current_route());
                            self.current_route = route.current_route();
                            if self.current_route == Route::Lan {
                                self.effective_bitrate = self.bitrate_limit;
                            }
                            self.update_bitrate();
                            let mtu = route.current_route().mtu();
                            control_waiting.retain(|packet: &PacedPacket| packet.bytes.len() <= mtu);
                            bulk_waiting.retain(|packet: &PacedPacket| packet.bytes.len() <= mtu);
                        }
                    }
                }
                _ = async {
                    tokio::select! {
                        _ = tick.tick() => {},
                        _ = tokio::time::sleep_until(media_due.into()) => {},
                    }
                } => {
                    let now = Instant::now();
                    ensure!(now.duration_since(last_received) < Duration::from_secs(25), "v5 会话超时");
                    if now.duration_since(background) >= Duration::from_millis(20) {
                        background = now;
                        let settings = server.store.settings();
                        ensure!(settings.allow_remote_control && (!settings.require_manual_approval || self.locally_approved)
                            && !server.store.telemetry().connected, "宿主已禁用设备组会话或已有其他远程会话");
                        if let Some(worker) = &self.capture { worker.update_policy(settings); }
                        self.poll_background_streams(&server, now)?;
                        self.flush_outbound_control()?;
                    }
                    flush_paced(&tx, &mut control_waiting)?;
                    flush_paced(&tx, &mut bulk_waiting)?;
                    let mut output = self.wire.poll_runtime(
                        now,
                        if control_waiting.is_empty() { MAX_BURST_BYTES } else { 0 },
                        if bulk_waiting.is_empty() { MAX_BURST_BYTES } else { 0 },
                    )?;
                    if let Some(report) = output.telemetry.take() {
                        self.maybe_adapt_bitrate(&report, now);
                        self.send_control(telemetry_json(&report))?;
                        status.send_replace(Some(report));
                    }
                    for packet in output.datagrams {
                        match packet.class {
                            PacketClass::Control => control_waiting.push_back(packet),
                            PacketClass::Bulk => bulk_waiting.push_back(packet),
                            _ => { let _ = tx.try_send(packet); }
                        }
                    }
                    flush_paced(&tx, &mut control_waiting)?;
                    flush_paced(&tx, &mut bulk_waiting)?;
                    if self.disconnect_requested_at.is_some_and(|at| now.duration_since(at) >= Duration::from_millis(500)) {
                        return Ok(());
                    }
                }
                received = route.recv_for_roaming() => {
                    let (bytes, roaming_peer) = received?;
                    if roaming_peer.is_some() && !is_roaming_ping(&bytes) {
                        continue;
                    }
                    if let Ok(message) = self.wire.ingest(&bytes, Instant::now()) {
                        if let Some(peer) = roaming_peer {
                            route.adopt_authenticated_peer(peer);
                            self.current_route = route.current_route();
                            self.wire.set_route(self.current_route);
                            self.update_bitrate();
                            let mtu = self.current_route.mtu();
                            control_waiting.retain(|packet: &PacedPacket| packet.bytes.len() <= mtu);
                            bulk_waiting.retain(|packet: &PacedPacket| packet.bytes.len() <= mtu);
                            self.capture_command(CaptureCommand::Keyframe);
                        }
                        last_received = Instant::now();
                        self.receive(message, &server)?;
                        if draining && self.route_drained {
                            route.release_drained_relay()?;
                            draining = false;
                        }
                    }
                }
                audio_pkt = async {
                    match audio_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some((pts_48khz, opus)) = audio_pkt {
                        let bytes = self.wire.send_opus(pts_48khz, &opus)?;
                        let _ = tx.try_send(PacedPacket { class: PacketClass::Realtime, bytes });
                    }
                }
                frame = async {
                    match self.capture.as_mut() {
                        Some(worker) => worker.frames.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match frame {
                        Some(CaptureFrame::Haptics(large, small)) => {
                            if let Ok(bytes) = self.wire.send_realtime(UdpChannel::GamepadHaptics, &[large, small]) {
                                let _ = tx.try_send(PacedPacket { class: PacketClass::Realtime, bytes });
                            }
                        }
                        Some(CaptureFrame::Cursor(position, shape)) => {
                            for packet in cursor_packets(&mut self.wire, position, shape)? {
                                let _ = tx.try_send(packet);
                            }
                        }
                        Some(CaptureFrame::Control(message)) => self.send_control(message)?,
                        Some(CaptureFrame::Failed(error)) => anyhow::bail!("{error}"),
                        None => { ensure!(self.cleaned, "宿主采集线程已退出"); }
                    }
                }
                result = async {
                    match prepare.as_mut() {
                        Some(task) => task.await,
                        None => std::future::pending().await,
                    }
                } => {
                    prepare = None;
                    let prepared = result??;
                    let is_keyframe = prepared.is_keyframe;
                    if let Ok(packets) = self.wire.seal_prepared_video(prepared) {
                        tx.publish_video_frame(packets, is_keyframe)?;
                    }
                }
                frame = async {
                    let Some(video) = video.as_mut() else { return std::future::pending().await; };
                    video.changed().await.ok()?;
                    let frame = video.borrow_and_update().clone();
                    if let Some(ref f) = frame {
                        f.taken.store(true, std::sync::atomic::Ordering::Release);
                    }
                    frame
                }, if prepare.is_none() && video.is_some() => {
                    if let (Some(frame), Some(plan)) = (frame, self.wire.video_preparation()) {
                        prepare = Some(tokio::task::spawn_blocking(move || plan.prepare(&frame.frame, frame.recovery)));
                    } else { video = None; }
                }
            }
        }
    }

    fn receive(&mut self, message: Received, server: &Arc<HostServer>) -> Result<()> {
        match message {
            Received::Input(events) => self.input(events),
            Received::Rfi(request) => self.capture_command(CaptureCommand::Recovery(request)),
            Received::Realtime(UdpChannel::Microphone, opus)
                if self.mode == StreamMode::Stream && self.mic_generation > 0 =>
            {
                self.mic_sequence = self.mic_sequence.wrapping_add(1);
                let encoded = AudioPacket {
                    frame_id: self.mic_sequence,
                    timestamp_us: u64::from(self.mic_sequence) * 10_000,
                    codec: AudioCodecId::Opus,
                    channels: 2,
                    sample_rate: 48_000,
                    sample_count: 480,
                    data: opus,
                }
                .encode();
                if let Some(report) = self.mic_uplink.process_packet(
                    &server.store.settings(),
                    self.mic_generation,
                    &encoded,
                ) {
                    self.send_mic_report(report)?;
                }
            }
            Received::Realtime(UdpChannel::SessionClose, _) => {
                self.control(Control::Disconnect, server)?
            }
            Received::Reliable(stream, messages) => {
                for bytes in messages {
                    let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
                        continue;
                    };
                    if stream != control_stream(&message) {
                        continue;
                    }
                    if let Ok(command) = serde_json::from_value(message) {
                        self.control(command, server)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn flush_paced(pacer: &PacerTx, pending: &mut VecDeque<PacedPacket>) -> Result<()> {
    use std::sync::mpsc::TrySendError;
    while let Some(packet) = pending.pop_front() {
        match pacer.try_send(packet) {
            Ok(()) => {}
            Err(TrySendError::Full(packet)) => {
                pending.push_front(packet);
                break;
            }
            Err(TrySendError::Disconnected(_)) => anyhow::bail!("v5 pacer stopped"),
        }
    }
    Ok(())
}

fn cursor_packets(
    wire: &mut Session,
    position: lumadesk_proto::media::CursorPosPacket,
    shape: Option<strata_core::v5::session::CursorShape>,
) -> Result<Vec<PacedPacket>> {
    let mut packets = if let Some(shape) = shape {
        wire.send_cursor_shape(&shape)?
    } else {
        Vec::new()
    };
    packets.push(wire.send_cursor(position)?);
    Ok(packets
        .into_iter()
        .map(|bytes| PacedPacket {
            class: PacketClass::Realtime,
            bytes,
        })
        .collect())
}

pub fn telemetry_json(report: &V5Telemetry) -> Value {
    json!({
        "type":"telemetry", "route":format!("{:?}",report.route),
        "rtt_ms":report.rtt_ms, "jitter_ms":report.jitter_ms,
        "fps":report.fps,"bitrate_kbps":report.bitrate_kbps,"loss_pct":report.loss_pct,
        "fec_recovered":report.fec_recovered,"nack_sent":report.nack_sent,"rfi_sent":report.rfi_sent,
        "codec":report.codec.map(|codec| format!("{codec:?}")),"width":report.width,"height":report.height,
    })
}

pub enum HostRoute {
    Network(MigratingRoute),
    #[cfg(test)]
    TestSocket(Arc<tokio::net::UdpSocket>, std::net::SocketAddr),
    SharedLan {
        server: Arc<HostServer>,
        peer: std::net::SocketAddr,
        packets: mpsc::Receiver<(std::net::SocketAddr, Vec<u8>)>,
    },
}

fn is_roaming_ping(bytes: &[u8]) -> bool {
    lumadesk_proto::media::UdpEnvelopeHeader::from_bytes(bytes)
        .is_ok_and(|header| header.channel == UdpChannel::UdpPing)
}

impl HostRoute {
    fn adopt_authenticated_peer(&mut self, source: std::net::SocketAddr) {
        match self {
            Self::Network(route) => route.adopt_authenticated_peer(source),
            Self::SharedLan { server, peer, .. } => {
                *peer = source;
                server.set_v5_lan_peer(Some(source));
            }
            #[cfg(test)]
            Self::TestSocket(_, peer) => *peer = source,
        }
    }

    fn current_route(&self) -> Route {
        match self {
            Self::Network(route) => route.current_route(),
            #[cfg(test)]
            Self::TestSocket(..) => Route::Lan,
            Self::SharedLan { .. } => Route::Lan,
        }
    }

    fn switch(&mut self, path: DirectPath) {
        if let Self::Network(route) = self {
            route.switch(path);
        }
    }

    fn release_drained_relay(&mut self) -> Result<()> {
        if let Self::Network(route) = self {
            route.release_drained_relay()?;
        }
        Ok(())
    }

    async fn send(&self, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Network(route) => route.send(bytes).await,
            #[cfg(test)]
            Self::TestSocket(socket, remote) => {
                socket.send_to(&bytes, *remote).await?;
                Ok(())
            }
            Self::SharedLan { server, peer, .. } => {
                ensure!(bytes.len() <= Route::Lan.mtu(), "LAN MTU exceeded");
                server
                    .shared_udp_socket()
                    .context("LAN UDP socket unavailable")?
                    .send_to(&bytes, *peer)
                    .await?;
                Ok(())
            }
        }
    }

    async fn recv_for_roaming(&mut self) -> Result<(Vec<u8>, Option<std::net::SocketAddr>)> {
        match self {
            Self::Network(route) => route.recv_for_roaming().await,
            #[cfg(test)]
            Self::TestSocket(socket, remote) => loop {
                let mut bytes = vec![0; 1500];
                let (count, peer) = socket.recv_from(&mut bytes).await?;
                bytes.truncate(count);
                if peer == *remote || is_roaming_ping(&bytes) {
                    return Ok((bytes, (peer != *remote).then_some(peer)));
                }
            },
            Self::SharedLan { peer, packets, .. } => loop {
                let (source, data) = packets.recv().await.context("LAN UDP receiver closed")?;
                if source == *peer || is_roaming_ping(&data) {
                    return Ok((data, (source != *peer).then_some(source)));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumadesk_net::HostStateStore;
    use lumadesk_proto::crypto::HostIdentity;
    use strata_core::{
        group::GroupSecret,
        v5::{
            lan::{accept_offline, connect_offline, ControllerAuth, HostAuth, OfflinePeer},
            signal::{Candidates, Mapping, NatProfile, PendingOffer},
        },
    };
    use tokio::net::UdpSocket;

    #[test]
    fn cursor_updates_use_stream_zero() -> Result<()> {
        use strata_core::v5::signal::accept_offer;
        let controller = HostIdentity::generate();
        let host = HostIdentity::generate();
        let nat = NatProfile {
            mapping: Mapping::Cone,
            port_stride: None,
        };
        let profile = StreamProfile {
            codec: "hevc".into(),
            width: 1920,
            height: 1080,
            fps: 120,
            bitrate_kbps: 8000,
            hdr: false,
            true_color_444: false,
            full_range_sdr: false,
            audio_enabled: false,
            hardware_cursor: true,
            scene_preset: "game_120hz".into(),
            mode: StreamMode::Stream,
        };
        let pending = PendingOffer::new(
            &controller,
            "client".into(),
            nat,
            Candidates::default(),
            profile.clone(),
        )?;
        let id = pending.offer().session_id;
        let (answer, keys) = accept_offer(
            pending.offer(),
            &controller.public_bytes(),
            &host,
            nat,
            Candidates::default(),
            profile,
        )?;
        let mut peer = Session::new(
            id,
            StreamMode::Stream,
            Route::Lan,
            strata_core::v5::session::Role::Controller,
            pending.finish(&answer, &host.public_bytes())?,
        );
        let mut sender = Session::new(
            id,
            StreamMode::Stream,
            Route::Lan,
            strata_core::v5::session::Role::Host,
            keys,
        );
        let position = lumadesk_proto::media::CursorPosPacket {
            cursor_seq: 1,
            shape_id: 2,
            x_norm: 300,
            y_norm: 400,
        };
        let packets = cursor_packets(&mut sender, position, None)?;
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].class, PacketClass::Realtime);
        assert!(
            matches!(peer.receive(&packets[0].bytes)?, Received::Cursor(cursor) if cursor == position)
        );
        Ok(())
    }

    struct TestDirectory(std::path::PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn offline_group_headless_host_transfers_file_and_runs_pty() -> Result<()> {
        let directory = TestDirectory(
            std::env::temp_dir().join(format!("strata-v5-loopback-{}", Uuid::new_v4())),
        );
        std::fs::create_dir(&directory.0)?;
        let store = HostStateStore::load_or_create(directory.0.join("host.json"));
        let mut settings = store.settings();
        settings.allow_remote_control = true;
        settings.require_manual_approval = false;
        settings.allow_terminal = true;
        settings.allow_clipboard = false;
        settings.allow_file_transfer = true;
        settings.file_save_dir = directory.0.to_string_lossy().into_owned();
        store.update_settings(settings);
        let server = Arc::new(HostServer::new(store));
        let identity = server.store.identity();
        let controller = HostIdentity::generate();
        let nat = NatProfile {
            mapping: Mapping::Cone,
            port_stride: None,
        };
        let profile = StreamProfile {
            codec: "hevc".into(),
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8000,
            hdr: false,
            true_color_444: false,
            full_range_sdr: false,
            audio_enabled: false,
            hardware_cursor: false,
            scene_preset: "office_444".into(),
            mode: StreamMode::Headless,
        };
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
        let client = UdpSocket::bind("127.0.0.1:0").await?;
        let remote = socket.local_addr()?;
        let group = GroupSecret::generate();
        let to_client = OfflinePeer {
            local_id: "host",
            peer_id: "client",
            pinned_peer: controller.public_bytes(),
        };
        let to_host = OfflinePeer {
            local_id: "client",
            peer_id: "host",
            pinned_peer: identity.public_bytes(),
        };
        let pending = PendingOffer::new(
            &controller,
            "client".into(),
            nat,
            Candidates::default(),
            profile.clone(),
        )?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let (local, peer) = tokio::try_join!(
            accept_offline(
                &socket,
                &to_client,
                &identity,
                HostAuth::Group(&group),
                profile.clone(),
                nat,
                deadline
            ),
            connect_offline(
                &client,
                remote,
                &to_host,
                pending,
                ControllerAuth::Group(&group),
                deadline
            ),
        )?;
        let host = HostSession::new(
            server,
            "client".into(),
            "test".into(),
            local.session,
            profile,
        )?;
        assert!(host.capture.is_none());
        let mut wire = peer.session;
        let (status, _) = watch::channel(None);
        let (_upgrade, upgrade) = watch::channel(None);
        let route = HostRoute::TestSocket(socket, local.remote_addr);
        let mut task = tokio::spawn(host.run(route, status, upgrade));
        let rebound = UdpSocket::bind("127.0.0.1:0").await?;
        let challenge = [11; 16];
        let probe = wire.send_realtime(UdpChannel::UdpPing, &challenge)?;
        let mut bad_probe = probe.clone();
        *bad_probe.last_mut().unwrap() ^= 1;
        rebound.send_to(&bad_probe, remote).await?;
        let mut buffer = [0; 1500];
        assert!(tokio::time::timeout(Duration::from_millis(60), rebound.recv(&mut buffer))
            .await.is_err());
        rebound.send_to(&probe, remote).await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let n = rebound.recv(&mut buffer).await?;
                if lumadesk_proto::media::UdpEnvelopeHeader::from_bytes(&buffer[..n])
                    .is_ok_and(|header| header.channel == UdpChannel::UdpPong)
                    && matches!(wire.receive(&buffer[..n]),
                        Ok(Received::Realtime(UdpChannel::UdpPong, echo)) if echo == challenge)
                {
                    break Ok::<_, anyhow::Error>(());
                }
            }
        }).await??;
        let client = rebound;
        let stock = b"v5 offline headless file";
        let hash: String = sha256_bytes(stock)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let command = |value: Value| serde_json::to_vec(&value).unwrap();
        wire.queue_reliable(
            ReliableStream::Control,
            &command(json!({"type":"terminal_open","term_id":1,"cols":80,"rows":25,"shell":"cmd"})),
        );
        for value in [
            json!({"type":"file_upload_init","transfer_id":"u","file_name":"hello.txt","total_size":stock.len(),"offset":0}),
            json!({"type":"file_chunk","transfer_id":"u","offset":0,"data_b64":STANDARD.encode(stock)}),
            json!({"type":"file_complete","transfer_id":"u","total_size":stock.len(),"sha256_hex":hash,"ok":true}),
        ] {
            wire.queue_reliable(ReliableStream::Bulk, &command(value));
        }
        let result = tokio::time::timeout(Duration::from_secs(12), async {
            let mut pulse = tokio::time::interval(Duration::from_millis(5));
            let mut bytes = [0; 1500];
            let mut ready = false;
            let mut pty = false;
            let mut uploaded = false;
            let mut telemetry = false;
            while !(pty && uploaded && telemetry) {
                tokio::select! {
                    result = &mut task => {
                        result??;
                        anyhow::bail!("host session ended before validation");
                    }
                    _ = pulse.tick() => {
                        for packet in wire.poll_runtime(Instant::now(), MAX_BURST_BYTES, MAX_BURST_BYTES)?.datagrams {
                            client.send_to(&packet.bytes, remote).await?;
                        }
                    }
                    result = client.recv(&mut bytes) => {
                        let count = result?;
                        if let Ok(Received::Reliable(stream, messages)) = wire.ingest(&bytes[..count], Instant::now()) {
                            for bytes in messages {
                                let value: Value = serde_json::from_slice(&bytes)?;
                                match value["type"].as_str() {
                                    Some("file_complete") => {
                                        assert_eq!(stream, ReliableStream::Bulk);
                                        ensure!(value["ok"] == true, "host upload failed: {value}");
                                        uploaded = true;
                                    }
                                    Some("terminal_status") if value["state"] == "ready" && !ready => {
                                        assert_eq!(stream, ReliableStream::Control);
                                        ready = true;
                                        wire.queue_reliable(ReliableStream::Control, &command(json!({
                                            "type":"terminal_data","term_id":1,
                                            "data_b64":STANDARD.encode(b"echo STRATA_V5_PTY_OK\r\n"),
                                        })));
                                    }
                                    Some("terminal_data") if ready => {
                                        let text = STANDARD.decode(value["data_b64"].as_str().unwrap_or_default())?;
                                        pty |= String::from_utf8_lossy(&text).contains("STRATA_V5_PTY_OK");
                                    }
                                    Some("telemetry") => {
                                        telemetry |= value["route"] == "Lan" && value["fps"].as_f64() == Some(0.0)
                                            && value["rtt_ms"].as_f64().is_some_and(|value| value > 0.0);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        }).await;
        task.abort();
        let _ = task.await;
        result??;
        assert_eq!(std::fs::read(directory.0.join("hello.txt"))?, stock);
        Ok(())
    }
}
