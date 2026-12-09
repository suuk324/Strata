use super::*;
use std::net::SocketAddr;
use strata_core::v5::{
    assist::{
        valid_assist_id, valid_device_code, AssistPinKey, AssistRole, AssistRoomClient,
        AssistSignalEnvelope, AssistSignaling,
    },
    diag::{diagnose_network, V5DiagReport},
    nat::{probe_default_nat, PunchCoordinator},
    relay::{ConnectionPath, HotUpgradeController, MigratingRoute, TurnNode, TurnTransportRace},
    session::{Role as SessionRole, Route, Session},
    signal::{
        accept_offer, accept_offer_with_turn, reject_offer, verify_offer_signature, Candidates,
        Mapping, NatProfile, PunchUpdate, SessionAnswer, SessionOffer, StreamMode, StreamProfile,
    },
    udp::{collect_v5_network_inventory, DualUdp, NetworkInventory},
};

#[cfg(test)]
#[derive(Default, Clone)]
pub(super) struct AssistTestHooks {
    pub skip_stun: bool,
    pub empty_inventory: bool,
    pub approval_override: Option<bool>,
}

pub(super) struct Active {
    pub peer: String,
    pub id: String,
    pub session_id: [u8; 16],
    pub updates: mpsc::Sender<Candidates>,
    pub answer_cache: Arc<Mutex<Option<SessionAnswer>>>,
}

pub(super) fn session_label(id: &[u8; 16]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn decode_key(value: &str) -> Option<[u8; 32]> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?
        .try_into()
        .ok()
}

fn select_custom(mode: &str, url: &str, username: &str, password: &str) -> Option<TurnNode> {
    if !matches!(mode, "custom" | "auto" | "cloudflare")
        || username.is_empty()
        || password.is_empty()
    {
        return None;
    }
    let (host, port) = lumadesk_net::turn::parse_turn_udp_host_port(url).ok()?;
    let mut node = TurnNode::standard(host, username.into(), password.into());
    node.udp_port = port;
    node.tcp_port = port;
    node.valid().then_some(node)
}

fn plaintext(encrypted: &str) -> Zeroizing<String> {
    Zeroizing::new(
        unprotect_bytes_b64(encrypted)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default(),
    )
}

async fn turn_race(server: &HostServer, cloudflare_lookup: bool) -> TurnTransportRace {
    let cfg = server.store.settings();
    let credential = plaintext(&cfg.turn_credential_dpapi_b64);
    let custom = select_custom(
        &cfg.turn_mode,
        &cfg.turn_server_url,
        &cfg.turn_username,
        &credential,
    );
    let cloudflare = if cfg.turn_mode != "off" {
        let known = server.turn_mgr.active_ice_credentials().filter(|ice| {
            lumadesk_net::turn::parse_turn_udp_host_port(&ice.turn_url)
                .is_ok_and(|(host, _)| host.eq_ignore_ascii_case("turn.cloudflare.com"))
        });
        let credentials = if known.is_none()
            && cloudflare_lookup
            && matches!(cfg.turn_mode.as_str(), "cloudflare" | "auto")
            && !cfg.cf_turn_key_id.trim().is_empty()
        {
            let token = plaintext(&cfg.cf_turn_api_token_dpapi_b64);
            lumadesk_net::turn::mint_cloudflare_turn_credentials(&cfg.cf_turn_key_id, &token, 3600)
                .await
                .ok()
        } else {
            known
        };
        credentials.map(|ice| {
            TurnNode::standard("turn.cloudflare.com".into(), ice.username, ice.credential)
        })
    } else {
        None
    };
    TurnTransportRace {
        custom,
        cloudflare,
        transaction_timeout: Duration::from_secs(3),
    }
}

fn profile(mut offer: StreamProfile, server: &HostServer) -> StreamProfile {
    let settings = server.store.settings();
    offer.codec = if offer.codec.eq_ignore_ascii_case("hevc") {
        "hevc"
    } else {
        "h264"
    }
    .into();
    offer.fps = offer.fps.clamp(15, settings.max_fps.clamp(15, 120) as u16);
    offer.bitrate_kbps = offer.bitrate_kbps.clamp(500, 50_000);
    offer.audio_enabled &= settings.audio_enabled && offer.mode != StreamMode::Headless;
    offer.true_color_444 &= !offer.hdr;
    offer.full_range_sdr &= !offer.hdr;
    offer
}

enum SignalSink {
    Group {
        commands: mpsc::Sender<HubCommand>,
        secret: GroupSecret,
        local: String,
        peer: String,
        label: String,
    },
    Assist {
        outbound: mpsc::Sender<AssistSignalEnvelope>,
        pin_key: AssistPinKey,
        identity: lumadesk_proto::crypto::HostIdentity,
        session_hex: String,
    },
}

impl SignalSink {
    async fn send(&self, signal: &V5Signal) -> Result<()> {
        match self {
            Self::Group {
                commands,
                secret,
                local,
                peer,
                label,
            } => {
                commands
                    .send(encrypted_signal(secret, local, peer, label, signal)?)
                    .await
                    .map_err(|_| anyhow!("device group signaling closed"))?;
            }
            Self::Assist {
                outbound,
                pin_key,
                identity,
                session_hex,
            } => {
                let env = pin_key.seal(AssistRole::Host, session_hex, signal, Some(identity))?;
                outbound
                    .send(env)
                    .await
                    .map_err(|_| anyhow!("assist signaling closed"))?;
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_offer(
    server: Arc<HostServer>,
    local: String,
    peer: String,
    label: String,
    group_code: Zeroizing<String>,
    commands: mpsc::Sender<HubCommand>,
    updates: mpsc::Receiver<Candidates>,
    status: watch::Sender<Option<V5Telemetry>>,
    topology: Arc<Mutex<Option<Value>>>,
    offer: SessionOffer,
    pinned_peer: [u8; 32],
    answer_cache: Arc<Mutex<Option<SessionAnswer>>>,
) -> Result<()> {
    let settings = server.store.settings();
    ensure!(
        settings.allow_remote_control
            && !settings.require_manual_approval
            && !server.store.telemetry().connected,
        "宿主不接受此设备空间连接"
    );
    let secret = GroupSecret::from_code(&group_code)?;
    let sink = SignalSink::Group {
        commands,
        secret,
        local,
        peer: peer.clone(),
        label: label.clone(),
    };
    serve_wan_offer(
        server,
        peer,
        label,
        sink,
        updates,
        status,
        topology,
        offer,
        pinned_peer,
        false,
        false,
        false,
        Some(answer_cache),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn serve_assist_offer(
    group: Arc<DeviceGroup>,
    peer: String,
    label: String,
    pin_key: AssistPinKey,
    outbound: mpsc::Sender<AssistSignalEnvelope>,
    updates: mpsc::Receiver<Candidates>,
    offer: SessionOffer,
    locally_approved: bool,
) -> Result<()> {
    let server = group.server.clone();
    let identity = server.store.identity().clone();
    let pinned_peer = offer.client_ed25519_pub;
    #[cfg(test)]
    let (skip_stun, empty_inventory) = {
        let hooks = group.test_hooks.lock().unwrap();
        (hooks.skip_stun, hooks.empty_inventory)
    };
    #[cfg(not(test))]
    let (skip_stun, empty_inventory) = (false, false);

    let sink = SignalSink::Assist {
        outbound,
        pin_key,
        identity,
        session_hex: label.clone(),
    };
    serve_wan_offer(
        server,
        peer,
        label,
        sink,
        updates,
        group.telemetry.clone(),
        group.topology.clone(),
        offer,
        pinned_peer,
        locally_approved,
        skip_stun,
        empty_inventory,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn serve_wan_offer(
    server: Arc<HostServer>,
    peer: String,
    label: String,
    sink: SignalSink,
    mut updates: mpsc::Receiver<Candidates>,
    status: watch::Sender<Option<V5Telemetry>>,
    topology: Arc<Mutex<Option<Value>>>,
    offer: SessionOffer,
    pinned_peer: [u8; 32],
    locally_approved: bool,
    skip_stun: bool,
    empty_inventory: bool,
    answer_cache: Option<Arc<Mutex<Option<SessionAnswer>>>>,
) -> Result<()> {
    let settings = server.store.settings();
    ensure!(
        settings.allow_remote_control
            && (!settings.require_manual_approval || locally_approved)
            && !server.store.telemetry().connected,
        "宿主当前不接受远程连接"
    );
    // The legacy media service still owns its configured port. This v5 attempt
    // advertises its own bound endpoint and keeps that socket through punching.
    let udp = Arc::new(if empty_inventory {
        DualUdp::bind_with_inventory(0, NetworkInventory::default())?
    } else {
        DualUdp::bind(0)?
    });
    let mut candidates = udp.inventory().candidates(udp.local_port()?);
    let mapping = async {
        if skip_stun || !settings.upnp_enabled {
            return None;
        }
        let endpoint = server
            .live_upnp_public_addr()?
            .parse::<std::net::SocketAddrV4>()
            .ok()?;
        let physical = udp.inventory().physical_v4;
        let lan = udp
            .inventory()
            .local
            .iter()
            .filter(|entry| physical.is_none() || entry.index == physical)
            .filter_map(|entry| match entry.ip {
                std::net::IpAddr::V4(ip)
                    if ip.is_private() && candidates.lan_v4.iter().any(|addr| *addr.ip() == ip) =>
                {
                    Some(ip)
                }
                _ => None,
            })
            .next()?;
        lumadesk_net::upnp::map_session_udp(lan, udp.local_port().ok()?, *endpoint.ip()).await
    };
    let nat_probe = async {
        if skip_stun {
            strata_core::v5::nat::NatProbe {
                samples: Vec::new(),
                profile: None,
            }
        } else {
            probe_default_nat(&udp, Duration::from_millis(500)).await
        }
    };
    let (measurement, lease, race) = tokio::join!(nat_probe, mapping, turn_race(&server, true));
    if let Some(ref lease) = lease {
        candidates.upnp_v4.push(lease.endpoint);
    }
    let local_nat = measurement.profile.unwrap_or(NatProfile {
        mapping: Mapping::Symmetric,
        port_stride: None,
    });
    let mut samples = measurement.samples;
    {
        let mut latest = topology.lock().unwrap();
        let report = latest.get_or_insert_with(|| json!({}));
        report["nat"] = json!(measurement.profile);
        report["stun"] = json!(samples.iter().map(|sample| json!({
            "server":sample.server,"mapped":sample.mapped,"rtt_ms":sample.rtt.as_secs_f64()*1000.0,
        })).collect::<Vec<_>>());
    }
    samples.sort_unstable_by_key(|sample| sample.rtt);
    for sample in samples {
        if let SocketAddr::V4(endpoint) = sample.mapped {
            if !candidates.srflx_v4.contains(&endpoint) {
                candidates.srflx_v4.push(endpoint);
            }
        }
    }
    let advertised_turns: Vec<TurnNode> = [&race.custom, &race.cloudflare]
        .into_iter()
        .flatten()
        .filter(|node| node.valid())
        .cloned()
        .collect();
    let negotiated = profile(offer.initial_stream_profile.clone(), &server);
    let (answer, keys) = accept_offer_with_turn(
        &offer,
        &pinned_peer,
        &server.store.identity(),
        local_nat,
        candidates,
        advertised_turns,
        negotiated.clone(),
    )?;
    if let Some(cache) = &answer_cache {
        *cache.lock().unwrap() = Some(answer.clone());
    }
    sink.send(&V5Signal::SessionAnswer(answer)).await?;
    let coordinator = Arc::new(PunchCoordinator {
        udp,
        auth: keys.punch_authenticator(offer.punch_token),
        controller: false,
        local_mapping: local_nat.mapping,
        peer_mapping: offer.nat_profile.mapping,
    });
    let has_turn = race.custom.is_some() || race.cloudflare.is_some();
    let started = tokio::time::Instant::now();
    let choice = if has_turn {
        let direct = coordinator.run(&offer.candidates);
        let relay = race.activate(started);
        tokio::pin!(direct, relay);
        tokio::select! {
            biased;
            Some(path) = &mut direct => ConnectionPath::Direct(path),
            relay = &mut relay => ConnectionPath::Relay(relay?),
        }
    } else {
        let direct = tokio::time::timeout(
            Duration::from_secs(8),
            coordinator.run(&offer.candidates),
        )
        .await
        .map_err(|_| anyhow!("直连穿透超时（8s）且未配置 TURN 中继"))?
        .ok_or_else(|| anyhow!("未能建立 P2P 直连且无可用 TURN 中继"))?;
        ConnectionPath::Direct(direct)
    };
    let (upgrade_tx, upgrade_rx) = watch::channel(None);
    let mut upgrade_job = None;
    let mut wire = Session::new(
        offer.session_id,
        negotiated.mode,
        Route::Wan,
        SessionRole::Host,
        keys,
    );
    let route = match choice {
        ConnectionPath::Direct(path) => {
            let route = MigratingRoute::direct(path);
            wire.set_route(route.current_route());
            route
        }
        ConnectionPath::Relay(allocation) => {
            let SocketAddr::V4(endpoint) = allocation.relayed_addr else {
                anyhow::bail!("TURN 中继需要 IPv4 候选");
            };
            let update = V5Signal::PunchUpdate(PunchUpdate {
                session_id: offer.session_id,
                candidates: Candidates {
                    relay_v4: vec![endpoint],
                    ..Candidates::default()
                },
            });
            sink.send(&update).await?;
            let remote = if let Some(addr) = offer.candidates.relay_v4.first() {
                *addr
            } else {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while let Some(update) = updates.recv().await {
                        if let Some(addr) = update.relay_v4.first() {
                            return Some(*addr);
                        }
                    }
                    None
                })
                .await?
                .context("对端未提供 TURN 中继候选")?
            };
            let mut route = MigratingRoute::new(allocation.attach(remote.into()).await?);
            wire.set_route(Route::Relay);
            let mut probe_tick = tokio::time::interval(Duration::from_millis(50));
            probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    tokio::select! {
                        _ = probe_tick.tick() => {
                            let challenge = lumadesk_proto::crypto::random_bytes::<16>();
                            if let Ok(ping) = wire.send_realtime(
                                lumadesk_proto::media::UdpChannel::UdpPing,
                                &challenge,
                            ) {
                                let _ = route.send(ping).await;
                            }
                        }
                        packet = route.recv() => {
                            if wire.ingest(&packet?, Instant::now()).is_ok() {
                                return Ok::<_, anyhow::Error>(());
                            }
                        }
                    }
                }
            })
            .await??;
            let coordinator = coordinator.clone();
            let remote = offer.candidates.clone();
            upgrade_job = Some(tokio::spawn(async move {
                HotUpgradeController::new(tokio::time::Instant::now(), Duration::from_millis(6))
                    .run_coordinated(
                        &coordinator,
                        &remote,
                        Duration::from_millis(800),
                        upgrade_tx,
                    )
                    .await
            }));
            route
        }
    };
    let result = crate::group_session::HostSession::new_approved(
        server.clone(),
        peer,
        label,
        wire,
        negotiated,
        locally_approved,
    )?
    .run(
        crate::group_session::HostRoute::Network(route),
        status,
        upgrade_rx,
    )
    .await;
    if let Some(job) = upgrade_job {
        job.abort();
    }
    result
}

impl DeviceGroup {
    pub fn v5_status(&self) -> Result<Value> {
        let inventory = collect_v5_network_inventory()?;
        let candidates = inventory.candidates(0);
        let latest = self.telemetry.borrow();
        let topology = self.topology.lock().unwrap().clone();
        Ok(json!({
            "active": self.state.lock().unwrap().host_active,
            "route": latest.as_ref().map(|report| format!("{:?}", report.route)),
            "telemetry": latest.as_ref().map(crate::group_session::telemetry_json),
            "topology": {
                "lan": candidates.lan_v4.iter().map(|ip| ip.ip()).collect::<Vec<_>>(),
                "usb": candidates.usb_v4.iter().map(|ip| ip.ip()).collect::<Vec<_>>(),
                "mesh": candidates.mesh_ips.iter().map(|ip| ip.ip()).collect::<Vec<_>>(),
                "ipv6": candidates.global_v6.iter().map(|ip| ip.ip()).collect::<Vec<_>>(),
                "tun_proxy": inventory.tun_proxy,
            },
            "nat": topology.as_ref().and_then(|report| report.get("nat")),
            "stun": topology.as_ref().and_then(|report| report.get("stun")),
            "diagnosis": topology,
        }))
    }

    pub fn v5_diagnose(&self) -> Result<Value> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let race = turn_race(&self.server, true).await;
            let report = diagnose_network(Duration::from_secs(2), Some(&race)).await?;
            let json = report_json(&report);
            *self.topology.lock().unwrap() = Some(json.clone());
            Ok(json)
        })
    }
}

fn report_json(report: &V5DiagReport) -> Value {
    let turn = |status: &strata_core::v5::diag::TurnStatus| {
        json!({"host":status.host, "protocols": status.protocols.iter().map(|(protocol, measurement)| {
            json!({"protocol": format!("{protocol:?}"), "rtt_ms": measurement.map(|m| m.rtt.as_secs_f64() * 1000.0),
                "loss_pct": measurement.map(|m| m.loss_pct())})
        }).collect::<Vec<_>>()})
    };
    json!({
        "summary": report.summary_zh(), "recommendations":report.recommendations_zh,
        "nat":report.nat_profile,
        "stun":report.stun.iter().map(|stun| json!({"server":stun.server,"mapped":stun.mapped,
            "rtt_ms":stun.rtt.map(|rtt| rtt.as_secs_f64() * 1000.0)})).collect::<Vec<_>>(),
        "custom_turn": report.custom_turn.as_ref().map(turn), "cloudflare_turn": report.cloudflare_turn.as_ref().map(turn),
        "interfaces": report.inventory.as_ref().map(|inventory| inventory.local.iter().map(|nic| json!({
            "name":nic.name, "ip":nic.ip, "index":nic.index,
        })).collect::<Vec<_>>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_turn_enabled_in_auto_and_cloudflare_modes() {
        for mode in ["auto", "custom", "cloudflare"] {
            let node = select_custom(mode, "turn:127.0.0.1:5349", "user", "password").unwrap();
            assert_eq!(
                (
                    node.host.as_str(),
                    node.udp_port,
                    node.tcp_port,
                    node.tls_port
                ),
                ("127.0.0.1", 5349, 5349, 443)
            );
        }
        assert!(select_custom("off", "turn:127.0.0.1:3478", "user", "password").is_none());
        assert!(select_custom("auto", "turn:127.0.0.1:3478", "user", "").is_none());
    }

    #[test]
    fn assistance_pin_attempts_expire_and_refresh_by_invitation() {
        let mut gate = PinGate::default();
        let start = Instant::now();
        for n in 0..3 {
            assert!(gate.admit("012345", start + Duration::from_secs(n)));
            gate.reject();
        }
        assert!(!gate.admit("012345", start + Duration::from_secs(3)));
        assert!(gate.admit("234567", start + Duration::from_secs(4)));
        assert!(!gate.admit("234567", start + Duration::from_secs(125)));
        let identity = [5; 32];
        assert_ne!(
            assistance_salt("123456789", &identity),
            assistance_salt("123456780", &identity)
        );
    }

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sha1_digest(data: &[u8]) -> [u8; 20] {
        let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 80];
            for (i, word) in chunk.chunks_exact(4).enumerate() {
                w[i] = u32::from_be_bytes(word.try_into().unwrap());
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = h;
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                    _ => (b ^ c ^ d, 0xCA62_C1D6u32),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = temp;
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
        }
        let mut out = [0u8; 20];
        for (i, word) in h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    async fn ws_write_frame(
        tx: &mut tokio::net::tcp::OwnedWriteHalf,
        opcode: u8,
        payload: &[u8],
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.push(0x80 | opcode);
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        tx.write_all(&frame).await?;
        Ok(())
    }

    async fn ws_read_frame(rx: &mut tokio::net::tcp::OwnedReadHalf) -> Result<(u8, Vec<u8>)> {
        use tokio::io::AsyncReadExt;
        let mut hdr = [0u8; 2];
        rx.read_exact(&mut hdr).await?;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = hdr[1] & 0x7F;
        let len = match len_code {
            126 => {
                let mut b = [0u8; 2];
                rx.read_exact(&mut b).await?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                rx.read_exact(&mut b).await?;
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mask = if masked {
            let mut m = [0u8; 4];
            rx.read_exact(&mut m).await?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        rx.read_exact(&mut payload).await?;
        if let Some(m) = mask {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= m[i % 4];
            }
        }
        Ok((opcode, payload))
    }

    #[derive(Default)]
    struct MockRoomState {
        hosts: HashMap<u64, mpsc::UnboundedSender<String>>,
        clients: HashMap<u64, mpsc::UnboundedSender<String>>,
        retained: Option<String>,
    }

    async fn spawn_mock_signal_room() -> Result<(String, tokio::task::JoinHandle<()>)> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let rooms: Arc<Mutex<HashMap<String, MockRoomState>>> = Arc::new(Mutex::new(HashMap::new()));
        let next_conn = Arc::new(AtomicU64::new(1));

        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let rooms = rooms.clone();
                let conn_id = next_conn.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let path = req_line.split_whitespace().nth(1).unwrap_or("");
                    let room_key = path.rsplit('/').next().unwrap_or("").to_owned();
                    let mut ws_key = String::new();
                    let mut is_host = false;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            if k.eq_ignore_ascii_case("sec-websocket-key") {
                                ws_key = v.trim().to_owned();
                            } else if k.eq_ignore_ascii_case("x-strata-signal-role")
                                && v.trim().eq_ignore_ascii_case("host")
                            {
                                is_host = true;
                            }
                        }
                    }
                    let valid_room = room_key.len() == 24
                        && room_key
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                    if !valid_room || ws_key.is_empty() {
                        let _ = write_half
                            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    }
                    let accept_raw =
                        sha1_digest(format!("{ws_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
                    let accept = base64::engine::general_purpose::STANDARD.encode(accept_raw);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    if write_half.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                    let retained = {
                        let mut map = rooms.lock().unwrap();
                        let state = map.entry(room_key.clone()).or_default();
                        if is_host {
                            state.hosts.insert(conn_id, tx);
                            None
                        } else {
                            state.clients.insert(conn_id, tx);
                            state.retained.clone()
                        }
                    };
                    if let Some(msg) = retained {
                        let _ = ws_write_frame(&mut write_half, 0x1, msg.as_bytes()).await;
                    }
                    let mut read_half = reader.into_inner();
                    let writer_task = tokio::spawn(async move {
                        while let Some(msg) = rx.recv().await {
                            if ws_write_frame(&mut write_half, 0x1, msg.as_bytes())
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                    while let Ok((opcode, payload)) = ws_read_frame(&mut read_half).await {
                        match opcode {
                            0x8 => break,
                            0x9 => continue,
                            0x1 => {
                                let Ok(text) = String::from_utf8(payload) else {
                                    continue;
                                };
                                if text.len() > 8192 {
                                    continue;
                                }
                                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                    continue;
                                };
                                let v_ok = val.get("v").and_then(Value::as_u64) == Some(2);
                                let ct_ok = val.get("ct_b64").and_then(Value::as_str).is_some();
                                let sig = val.get("sig_b64").and_then(Value::as_str);
                                if !v_ok || !ct_ok || sig.is_none_or(|s| is_host != !s.is_empty()) {
                                    continue;
                                }
                                let mut map = rooms.lock().unwrap();
                                let Some(state) = map.get_mut(&room_key) else {
                                    continue;
                                };
                                if is_host {
                                    state.retained = Some(text.clone());
                                    for peer in state.clients.values() {
                                        let _ = peer.send(text.clone());
                                    }
                                } else {
                                    for peer in state.hosts.values() {
                                        let _ = peer.send(text.clone());
                                    }
                                }
                            }
            _ => {}
                        }
                    }
                    writer_task.abort();
                    let mut map = rooms.lock().unwrap();
                    if let Some(state) = map.get_mut(&room_key) {
                        if is_host {
                            state.hosts.remove(&conn_id);
                        } else {
                            state.clients.remove(&conn_id);
                        }
                    }
                });
            }
        });

        Ok((format!("ws://{addr}"), handle))
    }

    #[derive(Default)]
    struct MockTurnState {
        next_port: u16,
        relays: HashMap<SocketAddr, mpsc::UnboundedSender<Vec<u8>>>,
        indications: std::sync::atomic::AtomicUsize,
        channel_data: std::sync::atomic::AtomicUsize,
    }

    async fn spawn_mock_forwarding_turn() -> Result<(u16, Arc<MockTurnState>, tokio::task::JoinHandle<()>)> {
        use lumadesk_proto::turn::*;
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, UdpSocket};

        let mut bound = None;
        for _ in 0..16 {
            let udp = UdpSocket::bind("127.0.0.1:0").await?;
            let port = udp.local_addr()?.port();
            if let Ok(tcp) = TcpListener::bind(("127.0.0.1", port)).await {
                bound = Some((port, udp, tcp));
                break;
            }
        }
        let (port, udp, tcp) = bound.context("failed to bind co-located UDP+TCP mock TURN")?;
        let state = Arc::new(MockTurnState {
            next_port: 52_000,
            ..Default::default()
        });
        let udp = Arc::new(udp);

        fn attr(buf: &mut Vec<u8>, kind: u16, value: &[u8]) {
            buf.extend(kind.to_be_bytes());
            buf.extend((value.len() as u16).to_be_bytes());
            buf.extend(value);
            buf.resize((buf.len() + 3) & !3, 0);
        }
        fn find_attr(mut fields: &[u8], wanted: u16) -> &[u8] {
            while fields.len() >= 4 {
                let kind = u16::from_be_bytes([fields[0], fields[1]]);
                let len = usize::from(u16::from_be_bytes([fields[2], fields[3]]));
                if fields.len() < len + 4 {
                    break;
                }
                if kind == wanted {
                    return &fields[4..4 + len];
                }
                let skip = 4 + ((len + 3) & !3);
                fields = fields.get(skip..).unwrap_or_default();
            }
            &[]
        }
        fn xor_v4(addr: SocketAddr) -> [u8; 8] {
            let SocketAddr::V4(v4) = addr else {
                panic!("IPv4 required")
            };
            let mut bytes = [0; 8];
            bytes[1] = 1;
            bytes[2..4].copy_from_slice(&(v4.port() ^ 0x2112u16).to_be_bytes());
            for (i, (left, right)) in v4.ip().octets().into_iter().zip(STUN_MAGIC_BYTES).enumerate()
            {
                bytes[4 + i] = left ^ right;
            }
            bytes
        }
        fn unxor_v4(bytes: &[u8]) -> Option<SocketAddr> {
            if bytes.len() < 8 || bytes[1] != 1 {
                return None;
            }
            let port = u16::from_be_bytes([bytes[2], bytes[3]]) ^ 0x2112;
            let mut ip = [0u8; 4];
            for (i, (left, right)) in bytes[4..8].iter().zip(STUN_MAGIC_BYTES).enumerate() {
                ip[i] = left ^ right;
            }
            Some(SocketAddr::from((ip, port)))
        }
        fn build_data_indication(peer: SocketAddr, data: &[u8]) -> Vec<u8> {
            let mut out = vec![0; 20];
            out[..2].copy_from_slice(&MSG_DATA_IND.to_be_bytes());
            out[4..8].copy_from_slice(&STUN_MAGIC_BYTES);
            out[8..20].copy_from_slice(&lumadesk_proto::crypto::random_bytes::<12>());
            attr(&mut out, 0x0012, &xor_v4(peer));
            attr(&mut out, 0x0013, data);
            let len = out.len() - 20;
            out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
            out
        }
        fn handle_turn_packet(
            packet: &[u8],
            state: &Arc<Mutex<MockTurnState>>,
            counters: &Arc<MockTurnState>,
            my_relayed: &mut Option<SocketAddr>,
            my_channels: &mut HashMap<u16, SocketAddr>,
            my_tx: &mpsc::UnboundedSender<Vec<u8>>,
        ) -> Option<Vec<u8>> {
            if let Some((chan, data)) = parse_channel_data(packet) {
                if let (Some(src), Some(&dst)) = (*my_relayed, my_channels.get(&chan)) {
                    counters.channel_data.fetch_add(1, Ordering::Relaxed);
                    let target = state.lock().unwrap().relays.get(&dst).cloned();
                    if let Some(target) = target {
                        let ind = build_data_indication(src, data);
                        let _ = target.send(ind);
                    }
                }
                return None;
            }
            if packet.len() < 20 {
                return None;
            }
            let req = u16::from_be_bytes([packet[0], packet[1]]);
            let fields = &packet[20..];
            let auth = !find_attr(fields, 0x0008).is_empty();
            if req == MSG_SEND_IND {
                if let (Some(src), Some(dst)) = (
                    *my_relayed,
                    unxor_v4(find_attr(fields, 0x0012)),
                ) {
                    let data = find_attr(fields, 0x0013);
                    counters.indications.fetch_add(1, Ordering::Relaxed);
                    let target = state.lock().unwrap().relays.get(&dst).cloned();
                    if let Some(target) = target {
                        let _ = target.send(build_data_indication(src, data));
                    }
                }
                return None;
            }
            let mut out = vec![0; 20];
            out[4..20].copy_from_slice(&packet[4..20]);
            let lifetime = 60u32.to_be_bytes();
            let resp = match req {
                MSG_ALLOCATE_REQ if !auth => {
                    attr(&mut out, 0x0009, &[0, 0, 4, 1]);
                    attr(&mut out, 0x0014, b"mock");
                    attr(&mut out, 0x0015, b"mock-nonce");
                    MSG_ALLOCATE_ERR
                }
                MSG_ALLOCATE_REQ => {
                    let relayed = {
                        let mut guard = state.lock().unwrap();
                        let p = guard.next_port;
                        guard.next_port += 1;
                        let addr = SocketAddr::from(([127, 0, 0, 1], p));
                        guard.relays.insert(addr, my_tx.clone());
                        addr
                    };
                    *my_relayed = Some(relayed);
                    attr(&mut out, 0x0016, &xor_v4(relayed));
                    attr(&mut out, 0x000d, &lifetime);
                    MSG_ALLOCATE_OK
                }
                MSG_REFRESH_REQ => {
                    if find_attr(fields, 0x000d) == [0; 4] {
                        if let Some(addr) = my_relayed.take() {
                            state.lock().unwrap().relays.remove(&addr);
                        }
                        attr(&mut out, 0x000d, &[0; 4]);
                    } else {
                        attr(&mut out, 0x000d, &lifetime);
                    }
                    MSG_REFRESH_OK
                }
                MSG_CREATE_PERM_REQ => MSG_CREATE_PERM_OK,
                MSG_CHANNEL_BIND_REQ => {
                    let ch = find_attr(fields, 0x000c);
                    let peer = unxor_v4(find_attr(fields, 0x0012));
                    if ch.len() >= 2 {
                        if let Some(peer) = peer {
                            my_channels.insert(u16::from_be_bytes([ch[0], ch[1]]), peer);
                        }
                    }
                    MSG_CHANNEL_BIND_OK
                }
                _ => return None,
            };
            out[..2].copy_from_slice(&resp.to_be_bytes());
            let len = out.len() - 20 + if auth { 24 } else { 0 };
            out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
            if auth {
                let key = compute_turn_ha1("u", "mock", "p");
                let integrity = hmac_sha1(&key, &out);
                attr(&mut out, 0x0008, &integrity);
            }
            Some(out)
        }

        let shared_map = Arc::new(Mutex::new(MockTurnState {
            next_port: 52_000,
            ..Default::default()
        }));
        let counters = state.clone();
        let udp_state = shared_map.clone();
        let udp_counters = state.clone();
        let udp_sock = udp.clone();
        let handle = tokio::spawn(async move {
            let udp_task = tokio::spawn(async move {
                let mut clients: HashMap<
                    SocketAddr,
                    (
                        Option<SocketAddr>,
                        HashMap<u16, SocketAddr>,
                        mpsc::UnboundedSender<Vec<u8>>,
                    ),
                > = HashMap::new();
                let mut buf = [0u8; 4096];
                loop {
                    let (len, peer) = match udp_sock.recv_from(&mut buf).await {
                        Ok(res) => res,
                        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                        Err(_) => break,
                    };
                    let entry = clients.entry(peer).or_insert_with(|| {
                        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
                        let s = udp_sock.clone();
                        tokio::spawn(async move {
                            while let Some(pkt) = rx.recv().await {
                                let _ = s.send_to(&pkt, peer).await;
                            }
                        });
                        (None, HashMap::new(), tx)
                    });
                    if let Some(reply) = handle_turn_packet(
                        &buf[..len],
                        &udp_state,
                        &udp_counters,
                        &mut entry.0,
                        &mut entry.1,
                        &entry.2,
                    ) {
                        let _ = entry.2.send(reply);
                    }
                }
            });
            while let Ok((stream, _)) = tcp.accept().await {
                let tcp_state = shared_map.clone();
                let tcp_counters = counters.clone();
                tokio::spawn(async move {
                    let (mut rx, mut tx) = stream.into_split();
                    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                    let writer = tokio::spawn(async move {
                        while let Some(pkt) = out_rx.recv().await {
                            let framed = encode_turn_tcp_frame(&pkt);
                            if tx.write_all(&framed).await.is_err() {
                                break;
                            }
                        }
                    });
                    let mut my_relayed = None;
                    let mut my_channels = HashMap::new();
                    let mut buffered = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        let Ok(n) = rx.read(&mut buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buffered.extend_from_slice(&buf[..n]);
                        while let Some((frame, consumed)) = extract_turn_tcp_frame(&buffered) {
                            buffered.drain(..consumed);
                            if let Some(reply) = handle_turn_packet(
                                &frame,
                                &tcp_state,
                                &tcp_counters,
                                &mut my_relayed,
                                &mut my_channels,
                                &out_tx,
                            ) {
                                let _ = out_tx.send(reply);
                            }
                        }
                    }
                    if let Some(addr) = my_relayed {
                        tcp_state.lock().unwrap().relays.remove(&addr);
                    }
                    writer.abort();
                });
            }
            udp_task.abort();
        });

        Ok((port, state, handle))
    }

    fn test_assist_profile(mode: StreamMode) -> StreamProfile {
        StreamProfile {
            codec: "hevc".into(),
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8000,
            hdr: false,
            true_color_444: false,
            full_range_sdr: true,
            audio_enabled: false,
            hardware_cursor: false,
            scene_preset: "office".into(),
            mode,
        }
    }

    fn setup_assist_host(
        dir: &std::path::Path,
        worker_url: &str,
        turn_port: Option<u16>,
    ) -> Result<(Arc<HostServer>, Arc<DeviceGroup>)> {
        let store = lumadesk_net::HostStateStore::load_or_create(dir.join("host.json"));
        let mut settings = store.settings();
        settings.allow_remote_control = true;
        settings.require_manual_approval = false;
        settings.signaling_mode = "cloudflare_custom".into();
        settings.custom_signaling_url = worker_url.to_owned();
        settings.upnp_enabled = false;
        store.update_settings(settings);
        if let Some(port) = turn_port {
            store.save_turn_config(
                serde_json::from_value(json!({
                    "turn_mode": "custom",
                    "turn_server_url": format!("turn:127.0.0.1:{port}"),
                    "turn_username": "u",
                    "turn_credential": "p",
                }))?,
            )?;
        }
        let server = Arc::new(HostServer::new(store));
        let group = DeviceGroup::new(server.clone());
        group.test_hooks.lock().unwrap().skip_stun = true;
        Ok((server, group))
    }

    #[tokio::test]
    async fn mode5_assist_code_and_pin_establishes_p2p_without_polluting_devices() -> Result<()> {
        let dir = TempDir(std::env::temp_dir().join(format!("strata-m5-p2p-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0)?;
        let (worker_url, signal_task) = spawn_mock_signal_room().await?;
        let (server, group) = setup_assist_host(&dir.0, &worker_url, None)?;
        let initial = server.store.state();
        let old_pin = initial.pin.clone();
        assert!(initial.paired_devices.is_empty());
        assert!(initial.device_group.is_none());

        let host_task = tokio::spawn(group.clone().run_v5_assist());
        tokio::time::sleep(Duration::from_millis(80)).await;

        let mut conn = strata_core::v5::assist::connect_assist(
            strata_core::v5::assist::AssistConnectConfig {
                device_code: initial.device_code.clone(),
                pin: Zeroizing::new(old_pin.clone()),
                controller_id: "assist-ctrl-p2p".into(),
                identity: lumadesk_proto::crypto::HostIdentity::generate(),
                signaling: AssistSignaling::Worker(worker_url),
                stream_profile: test_assist_profile(StreamMode::Headless),
                local_turn: None,
                cloudflare_turn: None,
                stun_servers: Some(Vec::new()),
                stun_timeout: Duration::from_millis(50),
                offer_timeout: Duration::from_secs(5),
                upnp_candidates: Vec::new(),
                network_inventory: None,
            },
        )
        .await?;
        assert!(matches!(conn.route.current_route(), Route::Lan | Route::Wan));
        assert_eq!(conn.host_ed25519_pub, server.store.identity().public_bytes());

        // Verify live encrypted HostSession control messages arrive over P2P
        let mut saw_caps = false;
        let mut saw_state = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !(saw_caps && saw_state) {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            anyhow::ensure!(!rem.is_zero(), "timed out waiting for HostSession control");
            match tokio::time::timeout(rem, conn.route.recv_session(&mut conn.session)).await? {
                Ok(strata_core::v5::relay::TransportEvent::Session(
                    strata_core::v5::session::Received::Reliable(
                        strata_core::v5::session::ReliableStream::Control,
                        msgs,
                    ),
                )) => {
                    for raw in msgs {
                        if let Ok(v) = serde_json::from_slice::<Value>(&raw) {
                            match v["type"].as_str() {
                                Some("capabilities") => saw_caps = true,
                                Some("host_state") => saw_state = true,
                _ => {}
                            }
                        }
                    }
                    for ack in conn.session.poll_reliable(
                        strata_core::v5::session::ReliableStream::Control,
                        Instant::now(),
                        0,
                    )? {
                        conn.route.send(ack).await?;
                    }
                }
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }

        // Send SessionClose and verify PIN rotated and device tables stayed completely clean
        let close = conn
            .session
            .send_realtime(lumadesk_proto::media::UdpChannel::SessionClose, &[1])?;
        conn.route.send(close).await?;
        drop(conn);
        tokio::time::timeout(Duration::from_secs(3), async {
            while group.state.lock().unwrap().host_active {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;

        let after = server.store.state();
        assert_ne!(after.pin, old_pin, "one-time PIN must be invalidated");
        assert!(after.paired_devices.is_empty(), "must not pollute paired_devices");
        assert!(after.device_group.is_none(), "must not pollute device_group");

        host_task.abort();
        signal_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn mode5_assist_falls_back_to_turn_after_900ms_when_direct_unreachable() -> Result<()> {
        let dir = TempDir(std::env::temp_dir().join(format!("strata-m5-turn-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0)?;
        let (worker_url, signal_task) = spawn_mock_signal_room().await?;
        let (turn_port, turn_state, turn_task) = spawn_mock_forwarding_turn().await?;
        let (server, group) = setup_assist_host(&dir.0, &worker_url, Some(turn_port))?;
        group.test_hooks.lock().unwrap().empty_inventory = true;
        let initial = server.store.state();

        let host_task = tokio::spawn(group.clone().run_v5_assist());
        tokio::time::sleep(Duration::from_millis(80)).await;

        let started = tokio::time::Instant::now();
        let mut conn = strata_core::v5::assist::connect_assist(
            strata_core::v5::assist::AssistConnectConfig {
                device_code: initial.device_code.clone(),
                pin: Zeroizing::new(initial.pin.clone()),
                controller_id: "assist-ctrl-turn".into(),
                identity: lumadesk_proto::crypto::HostIdentity::generate(),
                signaling: AssistSignaling::Worker(worker_url),
                stream_profile: test_assist_profile(StreamMode::Headless),
                local_turn: None,
                cloudflare_turn: None,
                stun_servers: Some(Vec::new()),
                stun_timeout: Duration::from_millis(50),
                offer_timeout: Duration::from_secs(5),
                upnp_candidates: Vec::new(),
                network_inventory: Some(NetworkInventory::default()),
            },
        )
        .await
        .context("connect_assist failed")?;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= strata_core::v5::relay::DIRECT_PROTECTION,
            "TURN fallback violated 900ms direct protection window: {elapsed:?}"
        );
        assert_eq!(conn.route.current_route(), Route::Relay);

        let mut saw_caps = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while !saw_caps {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            anyhow::ensure!(!rem.is_zero(), "timed out waiting for HostSession over TURN");
            match tokio::time::timeout(rem, conn.route.recv_session(&mut conn.session))
                .await
                .context("recv_session timeout over TURN")?
                .context("recv_session error over TURN")?
            {
                strata_core::v5::relay::TransportEvent::Session(
                    strata_core::v5::session::Received::Reliable(
                        strata_core::v5::session::ReliableStream::Control,
                        msgs,
                    ),
                ) => {
                    for raw in msgs {
                        if let Ok(v) = serde_json::from_slice::<Value>(&raw) {
                            if v["type"].as_str() == Some("capabilities") {
                                saw_caps = true;
                            }
                        }
                    }
                }
                strata_core::v5::relay::TransportEvent::RoundTrip(_) => {}
                _ => {}
            }
        }
        assert!(
            turn_state.indications.load(std::sync::atomic::Ordering::Relaxed) > 0
                || turn_state.channel_data.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "expected real TURN packet forwarding"
        );
        assert!(server.store.state().paired_devices.is_empty());

        let close = conn
            .session
            .send_realtime(lumadesk_proto::media::UdpChannel::SessionClose, &[1])?;
        conn.route.send(close).await?;
        drop(conn);
        host_task.abort();
        turn_task.abort();
        signal_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn mode5_assist_rejects_wrong_pin_reused_pin_and_manual_deny_without_polluting_devices(
    ) -> Result<()> {
        let dir =
            TempDir(std::env::temp_dir().join(format!("strata-m5-reject-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0)?;
        let (worker_url, signal_task) = spawn_mock_signal_room().await?;
        let (server, group) = setup_assist_host(&dir.0, &worker_url, None)?;
        let code = server.store.state().device_code;
        let first_pin = server.store.state().pin;
        let wrong_pin = if first_pin == "000000" {
            "000001".to_string()
        } else {
            "000000".to_string()
        };

        let host_task = tokio::spawn(group.clone().run_v5_assist());
        tokio::time::sleep(Duration::from_millis(80)).await;

        let make_cfg = |pin: &str, timeout: Duration| strata_core::v5::assist::AssistConnectConfig {
            device_code: code.clone(),
            pin: Zeroizing::new(pin.to_owned()),
            controller_id: "assist-ctrl-sec".into(),
            identity: lumadesk_proto::crypto::HostIdentity::generate(),
            signaling: AssistSignaling::Worker(worker_url.clone()),
            stream_profile: test_assist_profile(StreamMode::Headless),
            local_turn: None,
            cloudflare_turn: None,
            stun_servers: Some(Vec::new()),
            stun_timeout: Duration::from_millis(50),
            offer_timeout: timeout,
            upnp_candidates: Vec::new(),
            network_inventory: None,
        };

        // 1) Wrong PIN must be rejected and must not pollute paired_devices
        let bad = strata_core::v5::assist::connect_assist(make_cfg(
            &wrong_pin,
            Duration::from_millis(650),
        ))
        .await;
        assert!(bad.is_err(), "wrong PIN must be rejected");
        assert!(server.store.state().paired_devices.is_empty());

        // Wait past PinGate 500ms rate-limit, then succeed once with valid PIN
        tokio::time::sleep(Duration::from_millis(550)).await;
        let mut conn = strata_core::v5::assist::connect_assist(make_cfg(
            &first_pin,
            Duration::from_secs(4),
        ))
        .await?;
        let close = conn
            .session
            .send_realtime(lumadesk_proto::media::UdpChannel::SessionClose, &[1])?;
        conn.route.send(close).await?;
        drop(conn);
        tokio::time::timeout(Duration::from_secs(3), async {
            while group.state.lock().unwrap().host_active {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;

        // 2) Reusing the already-consumed PIN must be rejected
        tokio::time::sleep(Duration::from_millis(550)).await;
        let reused = strata_core::v5::assist::connect_assist(make_cfg(
            &first_pin,
            Duration::from_millis(650),
        ))
        .await;
        assert!(reused.is_err(), "reused invalidated PIN must be rejected");
        assert!(server.store.state().paired_devices.is_empty());

        // 3) Manual approval denied must reject immediately and consume PIN
        let mut settings = server.store.settings();
        settings.require_manual_approval = true;
        server.store.update_settings(settings);
        group.test_hooks.lock().unwrap().approval_override = Some(false);
        let third_pin = server.store.state().pin;
        tokio::time::sleep(Duration::from_millis(550)).await;
        let denied = strata_core::v5::assist::connect_assist(make_cfg(
            &third_pin,
            Duration::from_secs(3),
        ))
        .await;
        let err = match denied {
            Ok(_) => anyhow::bail!("denied manual approval must fail"),
            Err(e) => e,
        };
        assert!(
            format!("{err:#}").contains("本机未批准远程协助"),
            "unexpected manual denial error: {err:#}"
        );
        assert_ne!(server.store.state().pin, third_pin);

        // 4) Three wrong PIN guesses exhaust PinGate and rotate the PIN
        let mut settings = server.store.settings();
        settings.require_manual_approval = false;
        server.store.update_settings(settings);
        group.test_hooks.lock().unwrap().approval_override = None;
        let guarded_pin = server.store.state().pin;
        let wrong2 = if guarded_pin == "000000" {
            "000001".to_string()
        } else {
            "000000".to_string()
        };
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(550)).await;
            assert!(
                strata_core::v5::assist::connect_assist(make_cfg(
                    &wrong2,
                    Duration::from_millis(600),
                ))
                .await
                .is_err()
            );
        }
        assert_ne!(
            server.store.state().pin,
            guarded_pin,
            "PIN must rotate after 3 failed guesses"
        );
        assert!(server.store.state().paired_devices.is_empty());
        assert!(server.store.state().device_group.is_none());

        host_task.abort();
        signal_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn mode5_assist_without_turn_does_not_abort_at_900ms() -> Result<()> {
        let dir = TempDir(std::env::temp_dir().join(format!("strata-m5-noturn-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0)?;
        let (worker_url, signal_task) = spawn_mock_signal_room().await?;
        let (server, group) = setup_assist_host(&dir.0, &worker_url, None)?;
        group.test_hooks.lock().unwrap().empty_inventory = true;
        let initial = server.store.state();

        let host_task = tokio::spawn(group.clone().run_v5_assist());
        tokio::time::sleep(Duration::from_millis(80)).await;

        let started = tokio::time::Instant::now();
        let err = match strata_core::v5::assist::connect_assist(
            strata_core::v5::assist::AssistConnectConfig {
                device_code: initial.device_code.clone(),
                pin: Zeroizing::new(initial.pin.clone()),
                controller_id: "assist-ctrl-noturn".into(),
                identity: lumadesk_proto::crypto::HostIdentity::generate(),
                signaling: AssistSignaling::Worker(worker_url),
                stream_profile: test_assist_profile(StreamMode::Headless),
                local_turn: None,
                cloudflare_turn: None,
                stun_servers: Some(Vec::new()),
                stun_timeout: Duration::from_millis(50),
                offer_timeout: Duration::from_millis(1250),
                upnp_candidates: Vec::new(),
                network_inventory: Some(NetworkInventory::default()),
            },
        )
        .await
        {
            Ok(_) => anyhow::bail!("expected direct-only unreachable timeout when both inventories are empty"),
            Err(e) => e,
        };
        let elapsed = started.elapsed();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("no usable TURN transport"),
            "without TURN must NOT abort early at 900ms with 'no usable TURN transport': {msg}"
        );
        assert!(
            elapsed >= Duration::from_millis(1150),
            "must wait past 900ms direct window without killing punch early: {elapsed:?}"
        );

        host_task.abort();
        signal_task.abort();
        Ok(())
    }
}

impl DeviceGroup {
    pub fn v5_remove_device(&self, body: &[u8]) -> Result<Value> {
        #[derive(Deserialize)]
        struct Request {
            device_id: String,
        }
        let request = serde_json::from_slice::<Request>(body)?;
        let (config, secret) = self.settings()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(lumadesk_net::group_worker::remove_group_card(
            &config.worker,
            &secret.room_id(),
            &self.local_id(),
            &request.device_id,
        ))?;
        self.server.store.update_group_member_key(
            &config.secret_dpapi,
            &request.device_id,
            None,
        )?;
        self.state
            .lock()
            .unwrap()
            .devices
            .remove(&request.device_id);
        Ok(json!({"ok": true}))
    }
}

impl DeviceGroup {
    pub fn run_v5_assist(self: Arc<Self>) -> impl std::future::Future<Output = ()> + Send {
        run_v5_assist_loop(self)
    }

    pub async fn run_v5_lan(self: Arc<Self>) {
        'listener: loop {
            let mut packets = self.server.attach_v5_lan_transport();
            let mut reload = self.reload.subscribe();
            while let Some((remote, raw)) = packets.recv().await {
                if !(45..=Route::Lan.mtu()).contains(&raw.len()) {
                    continue;
                }
                let settings = self.server.store.settings();
                if !settings.allow_remote_control || self.server.store.telemetry().connected {
                    continue;
                }
                let state_config = self.server.store.state();
                let local = state_config.host_id.clone();
                let session_label = raw[..16]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                let mut group = None;
                let offer = if let Some(offer) = serde_json::from_slice::<V5Signal>(&raw[16..])
                    .ok()
                    .and_then(|signal| {
                        if let V5Signal::SessionOffer(offer) = signal {
                            Some(offer)
                        } else {
                            None
                        }
                    }) {
                    // Temporary controllers prove knowledge of the displayed one-time PIN
                    // inside the signed ephemeral session. They never become group members.
                    if session_label != super::v5::session_label(&offer.session_id)
                        || !self
                            .pin_gate
                            .lock()
                            .unwrap()
                            .admit(&state_config.pin, Instant::now())
                    {
                        continue;
                    }
                    Some((offer.clone(), offer.client_ed25519_pub))
                } else {
                    let Ok((cfg, secret)) = self.settings() else {
                        continue;
                    };
                    if !cfg.allow_direct || settings.require_manual_approval {
                        continue;
                    }
                    let opaque = URL_SAFE_NO_PAD.encode(&raw[16..]);
                    let offer = cfg.member_keys.iter().find_map(|(id, key)| {
                        let key = decode_key(key)?;
                        let decrypted = strata_core::v5::lan::open_group_signal(
                            &secret,
                            id,
                            &local,
                            &session_label,
                            &opaque,
                        )
                        .ok()?;
                        let V5Signal::SessionOffer(offer) = decrypted else {
                            return None;
                        };
                        (offer.client_device_id == *id
                            && super::v5::session_label(&offer.session_id) == session_label)
                            .then_some((offer, key))
                    });
                    group = Some(secret);
                    offer
                };
                let Some((offer, key)) = offer else {
                    continue;
                };
                let negotiated = profile(offer.initial_stream_profile.clone(), &self.server);
                let Ok((answer, keys)) = accept_offer(
                    &offer,
                    &key,
                    &self.server.store.identity(),
                    NatProfile {
                        mapping: Mapping::Cone,
                        port_stride: None,
                    },
                    Candidates::default(),
                    negotiated.clone(),
                ) else {
                    continue;
                };
                let response = V5Signal::SessionAnswer(answer);
                let ciphertext = if let Some(secret) = &group {
                    strata_core::v5::lan::seal_group_signal(
                        secret,
                        &local,
                        &offer.client_device_id,
                        &session_label,
                        &response,
                    )
                    .and_then(|reply| URL_SAFE_NO_PAD.decode(reply).map_err(Into::into))
                } else {
                    serde_json::to_vec(&response).map_err(Into::into)
                };
                let Ok(ciphertext) = ciphertext else {
                    continue;
                };
                let answer_packet = [offer.session_id.as_slice(), ciphertext.as_slice()].concat();
                if answer_packet.len() > Route::Lan.mtu() {
                    continue;
                }
                let Some(socket) = self.server.shared_udp_socket() else {
                    continue;
                };
                {
                    let mut state = self.state.lock().unwrap();
                    if state.host_active {
                        continue;
                    }
                    state.host_active = true;
                    state.active_peer = Some(offer.client_device_id.clone());
                }
                let _claim = LanClaim(self.clone());
                self.server.set_v5_lan_peer(Some(remote));
                let mut wire = Session::new(
                    offer.session_id,
                    negotiated.mode,
                    Route::Lan,
                    SessionRole::Host,
                    keys,
                );
                let mut locally_approved = false;
                let established = async {
                    socket.send_to(&answer_packet, remote).await?;
                    loop {
                        let (source, request) =
                            packets.recv().await.context("LAN ingress closed")?;
                        if source != remote {
                            continue;
                        }
                        if raw == request {
                            socket.send_to(&answer_packet, remote).await?;
                        } else if let Ok(strata_core::v5::session::Received::Realtime(
                            lumadesk_proto::media::UdpChannel::PunchProbe,
                            proof,
                        )) = wire.receive(&request)
                        {
                            let confirmed = if group.is_some() {
                                ensure!(proof.len() == 32, "invalid LAN confirmation");
                                proof
                            } else {
                                ensure!(proof.len() == 64, "invalid assistance proof");
                                let challenge: [u8; 32] = proof[..32].try_into()?;
                                let salt = assistance_salt(
                                    &state_config.device_code,
                                    &self.server.store.identity().public_bytes(),
                                );
                                let pin = Zeroizing::new(state_config.pin.clone());
                                let key = tokio::task::spawn_blocking(move || {
                                    lumadesk_proto::crypto::derive_v5_pin_key(&pin, &salt)
                                })
                                .await??;
                                let key = Zeroizing::new(key);
                                let expected = assistance_proof(&key, &challenge, false);
                                let diff = proof[32..]
                                    .iter()
                                    .zip(expected)
                                    .fold(0, |diff, (a, b)| diff | (a ^ b));
                                if diff != 0 {
                                    let exhausted = {
                                        let mut gate = self.pin_gate.lock().unwrap();
                                        gate.reject();
                                        gate.is_exhausted()
                                    };
                                    if exhausted {
                                        let _ = self.server.store.consume_v5_pin(&state_config.pin);
                                    }
                                    anyhow::bail!("assistance proof rejected");
                                }
                                if self.server.store.settings().require_manual_approval {
                                    ensure!(approve_assistance_for(&self).await?, "本机未批准远程协助");
                                    locally_approved = true;
                                }
                                ensure!(
                                    self.server.store.consume_v5_pin(&state_config.pin),
                                    "assistance PIN expired"
                                );
                                let mut receipt = challenge.to_vec();
                                receipt.extend(assistance_proof(&key, &challenge, true));
                                receipt
                            };
                            let receipt = wire.send_realtime(
                                lumadesk_proto::media::UdpChannel::PunchProbe,
                                &confirmed,
                            )?;
                            socket.send_to(&receipt, remote).await?;
                            socket.send_to(&receipt, remote).await?;
                            return Ok::<_, anyhow::Error>(());
                        }
                    }
                };
                let result = tokio::select! {
                    _ = self.disconnect.notified() => continue 'listener,
                    _ = reload.changed() => continue 'listener,
                    result = tokio::time::timeout(if group.is_none() && settings.require_manual_approval { Duration::from_secs(60) } else { Duration::from_secs(2) }, established) => result,
                };
                if !matches!(result, Ok(Ok(()))) {
                    continue 'listener;
                }
                match crate::group_session::HostSession::new_approved(
                    self.server.clone(),
                    offer.client_device_id,
                    session_label,
                    wire,
                    negotiated,
                    locally_approved,
                ) {
                    Ok(host) => {
                        let (_upgrade, upgrade_rx) = watch::channel(None);
                        let route = crate::group_session::HostRoute::SharedLan {
                            server: self.server.clone(),
                            peer: remote,
                            packets,
                        };
                        tokio::select! {
                            _ = self.disconnect.notified() => {},
                            _ = reload.changed() => {},
                            result = host.run(route, self.telemetry.clone(), upgrade_rx) => {
                                if let Err(error) = result { tracing::info!("v5 LAN session ended: {error:#}"); }
                            }
                        }
                    }
                    Err(error) => tracing::info!("v5 LAN setup rejected: {error:#}"),
                }
                continue 'listener;
            }
        }
    }
}

struct LanClaim(Arc<DeviceGroup>);

impl Drop for LanClaim {
    fn drop(&mut self) {
        self.0.server.set_v5_lan_peer(None);
        self.0.telemetry.send_replace(None);
        let mut state = self.0.state.lock().unwrap();
        state.host_active = false;
        state.active_peer = None;
    }
}

#[derive(Default)]
pub(super) struct PinGate {
    pin: Zeroizing<String>,
    issued: Option<Instant>,
    last_try: Option<Instant>,
    failures: u8,
}

impl PinGate {
    fn admit(&mut self, pin: &str, now: Instant) -> bool {
        if self.pin.as_str() != pin {
            self.pin = Zeroizing::new(pin.into());
            self.issued = Some(now);
            self.failures = 0;
        }
        let allowed = self.failures < 3
            && self
                .issued
                .is_some_and(|issued| now.duration_since(issued) < Duration::from_secs(120))
            && self
                .last_try
                .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(500));
        if allowed {
            self.last_try = Some(now);
        }
        allowed
    }

    fn reject(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }

    fn is_exhausted(&self) -> bool {
        self.failures >= 3
    }
}

struct ActiveAssist {
    id: String,
    session_id: [u8; 16],
    pin_key: AssistPinKey,
    updates: mpsc::Sender<Candidates>,
}

fn assist_signaling_from_settings(settings: &lumadesk_net::HostSettings) -> Option<AssistSignaling> {
    match settings.signaling_mode.as_str() {
        "direct_only" => None,
        "cloudflare_custom" => {
            let url = lumadesk_proto::signaling::sanitize_worker_url(&settings.custom_signaling_url);
            (!url.is_empty()).then_some(AssistSignaling::Worker(url))
        }
        _ => Some(AssistSignaling::Emqx(
            lumadesk_proto::signaling::DEFAULT_EMQX_WSS_URL.to_owned(),
        )),
    }
}

async fn derive_cached_pin_key(device_code: String, pin: String) -> Result<AssistPinKey> {
    tokio::task::spawn_blocking(move || AssistPinKey::derive(&device_code, &pin))
        .await
        .context("assist PIN key derivation panicked")?
}

async fn run_v5_assist_loop(group: Arc<DeviceGroup>) {
    let mut state_rx = group.server.store.subscribe_state();
    let mut reload = group.reload.subscribe();
    let mut backoff = Duration::from_secs(2);

    'daemon: loop {
        let _ = state_rx.borrow_and_update();
        let _ = reload.borrow_and_update();
        let st = group.server.store.state();
        let Some(signaling) = assist_signaling_from_settings(&st.settings) else {
            tokio::select! {
                changed = state_rx.changed() => {
                    if changed.is_err() { return; }
                }
                changed = reload.changed() => {
                    if changed.is_err() { return; }
                }
            }
            continue 'daemon;
        };
        if !valid_device_code(&st.device_code) {
            let _ = state_rx.changed().await;
            continue 'daemon;
        }

        let active_code = st.device_code.clone();
        let active_mode = st.settings.signaling_mode.clone();
        let active_url = st.settings.custom_signaling_url.trim().to_owned();

        let connect = AssistRoomClient::connect(&signaling, &active_code, AssistRole::Host);
        let room = tokio::select! {
            result = connect => result,
            changed = state_rx.changed() => {
                if changed.is_err() { return; }
                continue 'daemon;
            }
            changed = reload.changed() => {
                if changed.is_err() { return; }
                continue 'daemon;
            }
        };
        let mut room = match room {
            Ok(room) => {
                backoff = Duration::from_secs(2);
                room
            }
            Err(error) => {
                tracing::debug!("v5 assist signaling connect failed: {error:#}");
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    changed = state_rx.changed() => {
                        if changed.is_err() { return; }
                    }
                    changed = reload.changed() => {
                        if changed.is_err() { return; }
                    }
                }
                backoff = (backoff * 2).min(Duration::from_secs(20));
                continue 'daemon;
            }
        };

        let mut cached_pin = st.pin.clone();
        let mut cached_key = derive_cached_pin_key(active_code.clone(), cached_pin.clone())
            .await
            .ok();
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<AssistSignalEnvelope>(32);
        let mut assist_tasks = tokio::task::JoinSet::new();
        let mut active: Option<ActiveAssist> = None;
        let mut ping_tick = tokio::time::interval(Duration::from_secs(20));
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ping_tick.tick().await;

        loop {
            tokio::select! {
                changed = reload.changed() => {
                    if changed.is_err() { return; }
                    let next = group.server.store.state();
                    if next.device_code != active_code
                        || next.settings.signaling_mode != active_mode
                        || (active_mode == "cloudflare_custom"
                            && next.settings.custom_signaling_url.trim() != active_url)
                    {
                        break;
                    }
                }
                changed = state_rx.changed() => {
                    if changed.is_err() { return; }
                    let next = group.server.store.state();
                    if next.device_code != active_code
                        || next.settings.signaling_mode != active_mode
                        || (active_mode == "cloudflare_custom"
                            && next.settings.custom_signaling_url.trim() != active_url)
                    {
                        break;
                    }
                    if next.pin != cached_pin {
                        cached_pin = next.pin.clone();
                        cached_key = derive_cached_pin_key(active_code.clone(), cached_pin.clone())
                            .await
                            .ok();
                    }
                }
                _ = group.disconnect.notified() => {
                    if let Some(host) = active.take() {
                        assist_tasks.abort_all();
                        group.telemetry.send_replace(None);
                        {
                            let mut state = group.state.lock().unwrap();
                            state.host_active = false;
                            state.active_peer = None;
                        }
                        let close = V5Signal::SessionClose(strata_core::v5::signal::SessionClose {
                            session_id: host.session_id,
                            reason: "host_disconnect".into(),
                        });
                        if let Ok(env) = host.pin_key.seal(
                            AssistRole::Host,
                            &host.id,
                            &close,
                            Some(&group.server.store.identity()),
                        ) {
                            let _ = room.send_envelope(&env).await;
                        }
                    }
                }
                Some(env) = outbound_rx.recv() => {
                    if room.send_envelope(&env).await.is_err() {
                        break;
                    }
                }
                ended = assist_tasks.join_next(), if !assist_tasks.is_empty() => {
                    if let Some(Ok(Err(error))) = ended {
                        tracing::info!("v5 assist session ended: {error:#}");
                    }
                    active = None;
                    group.telemetry.send_replace(None);
                    {
                        let mut state = group.state.lock().unwrap();
                        state.host_active = false;
                        state.active_peer = None;
                    }
                }
                _ = ping_tick.tick() => {
                    if room.send_keepalive().await.is_err() {
                        break;
                    }
                }
                incoming = room.recv_envelope() => {
                    let Ok(env) = incoming else { break; };
                    if let Some(host) = active.as_ref().filter(|h| h.id == env.session) {
                        if let Ok(signal) = host.pin_key.open(
                            AssistRole::Controller,
                            Some(&host.id),
                            &env,
                            60,
                        ) {
                            match signal {
                                V5Signal::PunchUpdate(update) if update.session_id == host.session_id => {
                                    let _ = host.updates.try_send(update.candidates);
                                }
                                V5Signal::SessionClose(close) if close.session_id == host.session_id => {
                                    assist_tasks.abort_all();
                                }
                _ => {}
                            }
                        }
                        continue;
                    }

                    let current = group.server.store.state();
                    if current.device_code != active_code {
                        break;
                    }
                    if current.pin != cached_pin {
                        cached_pin = current.pin.clone();
                        cached_key = derive_cached_pin_key(active_code.clone(), cached_pin.clone())
                            .await
                            .ok();
                    }
                    let Some(ref key) = cached_key else {
                        continue;
                    };
                    let admitted = {
                        let mut gate = group.pin_gate.lock().unwrap();
                        gate.admit(&current.pin, Instant::now())
                    };
                    if !admitted {
                        continue;
                    }
                    let Ok(signal) = key.open(AssistRole::Controller, None, &env, 60) else {
                        let exhausted = {
                            let mut gate = group.pin_gate.lock().unwrap();
                            gate.reject();
                            gate.is_exhausted()
                        };
                        if exhausted {
                            let _ = group.server.store.consume_v5_pin(&current.pin);
                        }
                        continue;
                    };
                    let V5Signal::SessionOffer(offer) = signal else {
                        continue;
                    };
                    if !valid_assist_id(&offer.client_device_id)
                        || session_label(&offer.session_id) != env.session
                        || verify_offer_signature(&offer).is_err()
                    {
                        continue;
                    }
                    if !group.server.store.consume_v5_pin(&current.pin) {
                        continue;
                    }
                    let session_key = key.clone();
                    let next_pin = group.server.store.state().pin;
                    cached_pin = next_pin.clone();
                    cached_key = derive_cached_pin_key(active_code.clone(), next_pin)
                        .await
                        .ok();

                    let send_rejection = |reason: &str| {
                        let negotiated = profile(offer.initial_stream_profile.clone(), &group.server);
                        let answer = reject_offer(
                            &offer,
                            &group.server.store.identity(),
                            reason,
                            NatProfile {
                                mapping: Mapping::Symmetric,
                                port_stride: None,
                            },
                            negotiated,
                        )
                        .ok()?;
                        session_key
                            .seal(
                                AssistRole::Host,
                                &env.session,
                                &V5Signal::SessionAnswer(answer),
                                Some(&group.server.store.identity()),
                            )
                            .ok()
                    };

                    if !current.settings.allow_remote_control
                        || group.server.store.telemetry().connected
                        || group.state.lock().unwrap().host_active
                    {
                        if let Some(reject_env) = send_rejection("宿主当前不允许远程协助") {
                            let _ = room.send_envelope(&reject_env).await;
                        }
                        continue;
                    }

                    let locally_approved = if current.settings.require_manual_approval {
                        if !approve_assistance_for(&group).await.unwrap_or(false) {
                            if let Some(reject_env) = send_rejection("本机未批准远程协助") {
                                let _ = room.send_envelope(&reject_env).await;
                            }
                            continue;
                        }
                        true
                    } else {
                        false
                    };

                    let claimed = {
                        let mut state = group.state.lock().unwrap();
                        if state.host_active || group.server.store.telemetry().connected {
                            false
                        } else {
                            state.host_active = true;
                            state.active_peer = Some(offer.client_device_id.clone());
                            true
                        }
                    };
                    if !claimed {
                        if let Some(reject_env) = send_rejection("宿主已有远程会话") {
                            let _ = room.send_envelope(&reject_env).await;
                        }
                        continue;
                    }

                    let (updates_tx, updates_rx) = mpsc::channel(16);
                    active = Some(ActiveAssist {
                        id: env.session.clone(),
                        session_id: offer.session_id,
                        pin_key: session_key.clone(),
                        updates: updates_tx,
                    });
                    assist_tasks.spawn(serve_assist_offer(
                        group.clone(),
                        offer.client_device_id.clone(),
                        env.session.clone(),
                        session_key,
                        outbound_tx.clone(),
                        updates_rx,
                        offer,
                        locally_approved,
                    ));
                }
            }
        }

        if active.is_some() {
            assist_tasks.shutdown().await;
            group.telemetry.send_replace(None);
            let mut state = group.state.lock().unwrap();
            state.host_active = false;
            state.active_peer = None;
        }
    }
}

async fn approve_assistance_for(group: &DeviceGroup) -> Result<bool> {
    #[cfg(test)]
    if let Some(decision) = group.test_hooks.lock().unwrap().approval_override {
        return Ok(decision);
    }
    let _ = group;
    approve_assistance().await
}

fn assistance_salt(code: &str, identity: &[u8; 32]) -> [u8; 16] {
    let mut context = b"strata-v5-assistance-".to_vec();
    context.extend(code.as_bytes());
    let tag = lumadesk_proto::crypto::hmac_sha256(identity, &context);
    tag[..16].try_into().expect("16-byte assistance salt")
}

fn assistance_proof(key: &[u8; 32], challenge: &[u8; 32], host: bool) -> [u8; 32] {
    let mut context = b"strata-v5-assistance-proof".to_vec();
    context.push(u8::from(host));
    context.extend(challenge);
    lumadesk_proto::crypto::hmac_sha256(key, &context)
}

async fn approve_assistance() -> Result<bool> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::{
        core::w,
        Win32::UI::WindowsAndMessaging::{
            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO,
        },
    };
    static PROMPT_ACTIVE: AtomicBool = AtomicBool::new(false);
    if PROMPT_ACTIVE.swap(true, Ordering::AcqRel) {
        return Ok(false);
    }
    Ok(tokio::task::spawn_blocking(|| {
        struct Prompt;
        impl Drop for Prompt {
            fn drop(&mut self) {
                PROMPT_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _prompt = Prompt;
        (unsafe {
            MessageBoxW(
                None,
                w!("对方已验证一次性验证码。是否允许本次远程协助？"),
                w!("Strata Remote"),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND,
            )
        }) == IDYES
    })
    .await?)
}
