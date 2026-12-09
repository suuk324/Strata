use std::time::Instant;

use anyhow::{Context, Result};
use lumadesk_proto::{crypto::HostIdentity, media::UdpChannel};
use strata_core::{
    group::GroupSecret,
    v5::{
        lan::{open_group_signal, seal_group_signal},
        session::{Received, ReliableStream, Role, Route, Session},
        signal::{
            accept_offer, Candidates, Mapping, NatProfile, PendingOffer, StreamMode, StreamProfile,
            V5Signal,
        },
    },
};

const NAT: NatProfile = NatProfile {
    mapping: Mapping::Cone,
    port_stride: None,
};

fn profile(mode: StreamMode) -> StreamProfile {
    StreamProfile {
        codec: "hevc".into(),
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_kbps: 12_000,
        hdr: false,
        true_color_444: false,
        full_range_sdr: false,
        audio_enabled: true,
        hardware_cursor: true,
        scene_preset: "office".into(),
        mode,
    }
}

fn establish(mode: StreamMode, route: Route) -> Result<(Session, Session)> {
    let client = HostIdentity::generate();
    let host = HostIdentity::generate();
    let pending = PendingOffer::new(
        &client,
        "client".into(),
        NAT,
        Candidates::default(),
        profile(mode),
    )?;
    let id = pending.offer().session_id;
    let auth = GroupSecret::generate();
    let session = hex::encode(id);
    let sealed = seal_group_signal(
        &auth,
        "client",
        "host",
        &session,
        &V5Signal::SessionOffer(pending.offer().clone()),
    )?;
    assert!(open_group_signal(
        &GroupSecret::generate(),
        "client",
        "host",
        &session,
        &sealed
    )
    .is_err());
    assert!(open_group_signal(&auth, "host", "client", &session, &sealed).is_err());
    let V5Signal::SessionOffer(mut offer) =
        open_group_signal(&auth, "client", "host", &session, &sealed)?
    else {
        panic!("expected authenticated offer");
    };
    assert!(accept_offer(
        &offer,
        &host.public_bytes(),
        &host,
        NAT,
        Candidates::default(),
        profile(mode)
    )
    .is_err());
    offer.punch_token[0] ^= 1;
    assert!(accept_offer(
        &offer,
        &client.public_bytes(),
        &host,
        NAT,
        Candidates::default(),
        profile(mode)
    )
    .is_err());
    offer.punch_token[0] ^= 1;
    let (answer, host_keys) = accept_offer(
        &offer,
        &client.public_bytes(),
        &host,
        NAT,
        Candidates::default(),
        profile(mode),
    )?;
    let reply = seal_group_signal(
        &auth,
        "host",
        "client",
        &session,
        &V5Signal::SessionAnswer(answer),
    )?;
    let V5Signal::SessionAnswer(answer) =
        open_group_signal(&auth, "host", "client", &session, &reply)?
    else {
        panic!("expected authenticated answer");
    };
    let client_keys = pending.finish(&answer, &host.public_bytes())?;
    Ok((
        Session::new(id, mode, route, Role::Controller, client_keys),
        Session::new(id, mode, route, Role::Host, host_keys),
    ))
}

#[test]
fn signed_offline_handshake_and_encrypted_bidirectional_confirmation() -> Result<()> {
    let (mut client, mut host) = establish(StreamMode::Stream, Route::Lan)?;
    let datagram = client.send_realtime(UdpChannel::UdpPing, &[1; 16])?;
    assert!(client.receive(&datagram).is_err());
    assert!(
        matches!(host.receive(&datagram)?, Received::Realtime(UdpChannel::UdpPing, bytes) if bytes == [1; 16])
    );
    assert!(host.receive(&datagram).is_err());
    let reply = host.send_realtime(UdpChannel::UdpPong, &[1; 16])?;
    assert!(
        matches!(client.receive(&reply)?, Received::Realtime(UdpChannel::UdpPong, bytes) if bytes == [1; 16])
    );
    Ok(())
}

#[test]
fn mtu_caps_include_aead_and_wire_header() -> Result<()> {
    let (mut client, mut host) = establish(StreamMode::Stream, Route::Lan)?;
    for (route, mtu) in [(Route::Lan, 1360), (Route::Wan, 1180), (Route::Relay, 1100)] {
        client.set_route(route);
        host.set_route(route);
        let largest = client.send_realtime(UdpChannel::Video, &vec![0; mtu - 32])?;
        assert_eq!(largest.len(), mtu);
        assert!(host.receive(&largest).is_ok());
        assert!(client
            .send_realtime(UdpChannel::Video, &vec![0; mtu - 31])
            .is_err());
    }
    Ok(())
}

#[test]
fn headless_terminal_and_bulk_survive_video_rejection() -> Result<()> {
    let (mut client, mut host) = establish(StreamMode::Headless, Route::Relay)?;
    assert!(client.send_realtime(UdpChannel::Video, b"video").is_err());
    let at = Instant::now();
    let file = vec![0xA5; 96 * 1024];
    client.queue_reliable(ReliableStream::Bulk, &file);
    client.queue_reliable(ReliableStream::Control, b"terminal");
    let control = client.poll_reliable(ReliableStream::Control, at, 1)?;
    assert!(
        matches!(host.receive(&control[0])?, Received::Reliable(ReliableStream::Control, messages)
        if messages == [b"terminal".to_vec()])
    );

    for channel in [
        UdpChannel::Input,
        UdpChannel::CursorPos,
        UdpChannel::Microphone,
    ] {
        let realtime = client.send_realtime(channel, b"interactive")?;
        assert!(
            matches!(host.receive(&realtime)?, Received::Realtime(actual, payload)
            if actual == channel && payload == b"interactive")
        );
    }

    let mut recovered = Vec::new();
    for _ in 0..32 {
        for datagram in client.poll_reliable(ReliableStream::Bulk, Instant::now(), 8)? {
            assert!(datagram.len() <= 1100);
            if let Received::Reliable(ReliableStream::Bulk, messages) = host.receive(&datagram)? {
                recovered.extend(messages);
            }
        }
        for ack in host.poll_reliable(ReliableStream::Bulk, Instant::now(), 0)? {
            client.receive(&ack)?;
        }
        if !recovered.is_empty() {
            break;
        }
    }
    assert_eq!(recovered, [file]);
    Ok(())
}

#[test]
fn nat_grid_parameters_preserve_disjoint_wave_budget() {
    use std::collections::HashSet;

    let [first, second] = strata_core::v5::nat::cone_port_waves();
    assert_eq!(first.len(), 512);
    assert_eq!(second.len(), 512);
    assert!(first.windows(2).all(|ports| ports[1] - ports[0] == 126));
    for (base, offset) in first.iter().step_by(2).zip(&second[..256]) {
        assert_eq!(offset - base, 63);
    }
    let unique: HashSet<_> = first.iter().chain(&second).collect();
    assert_eq!(unique.len(), 1024);
}

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
    time::Duration,
};
use strata_core::v5::{
    lan::{accept_offline, connect_offline, ControllerAuth, HostAuth, OfflinePeer, OneTimePin},
    nat::{DirectKind, PunchAuthenticator, PunchCoordinator, SYMMETRIC_SOCKET_COUNT},
    udp::{DualUdp, InterfaceAddress, NetworkInventory},
};
use tokio::{
    net::UdpSocket,
    time::{timeout, Instant as Clock},
};

const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;

#[tokio::test]
async fn offline_udp_group_and_one_time_pin() -> Result<()> {
    let host = HostIdentity::generate();
    let controller = HostIdentity::generate();
    let to_host = OfflinePeer {
        local_id: "controller",
        peer_id: "host",
        pinned_peer: host.public_bytes(),
    };
    let to_client = OfflinePeer {
        local_id: "host",
        peer_id: "controller",
        pinned_peer: controller.public_bytes(),
    };
    let client_socket = UdpSocket::bind((LOOPBACK, 0)).await?;
    let host_socket = UdpSocket::bind((LOOPBACK, 0)).await?;
    let remote = host_socket.local_addr()?;
    let group = GroupSecret::generate();
    let wrong_group = GroupSecret::generate();
    let (digits, mut ticket) = OneTimePin::issue(Clock::now());
    let wrong_digits = if digits.as_str() == "000000" {
        "000001"
    } else {
        "000000"
    };
    let salt = ticket.salt;
    for case in 0..5 {
        let (client_auth, host_auth) = match case {
            0 => (ControllerAuth::Group(&group), HostAuth::Group(&group)),
            1 => (ControllerAuth::Group(&wrong_group), HostAuth::Group(&group)),
            2 => (
                ControllerAuth::Pin {
                    digits: wrong_digits,
                    salt,
                },
                HostAuth::Pin(&mut ticket),
            ),
            _ => (
                ControllerAuth::Pin {
                    digits: &digits,
                    salt,
                },
                HostAuth::Pin(&mut ticket),
            ),
        };
        let pending = PendingOffer::new(
            &controller,
            "controller".into(),
            NAT,
            Candidates::default(),
            profile(StreamMode::Headless),
        )?;
        let window = if case == 0 || case == 1 {
            Duration::from_millis(300)
        } else {
            Duration::from_secs(2)
        };
        let deadline = Clock::now() + window;
        let (client, server) = tokio::join!(
            connect_offline(
                &client_socket,
                remote,
                &to_host,
                pending,
                client_auth,
                deadline
            ),
            accept_offline(
                &host_socket,
                &to_client,
                &host,
                host_auth,
                profile(StreamMode::Headless),
                NAT,
                deadline
            ),
        );
        if matches!(case, 0 | 3) {
            let mut client = client?.session;
            let mut server = server?.session;
            assert!(
                matches!(server.receive(&client.send_realtime(UdpChannel::Microphone, b"opus")?)?,
                Received::Realtime(UdpChannel::Microphone, payload) if payload == b"opus")
            );
        } else {
            assert!(
                client.is_err() && server.is_err(),
                "unauthorized case {case}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn dual_udp_buffers_and_clat_is_advertisement_only() -> Result<()> {
    let local = [
        ("cellular-clat", "192.0.0.7"),
        ("iPhone USB", "172.20.10.6"),
        ("rndis", "192.168.42.42"),
        ("tailscale", "100.64.1.2"),
        ("WireGuard", "10.1.1.2"),
        ("ethernet", "192.168.0.2"),
        ("ethernet", "2400::2"),
    ]
    .into_iter()
    .map(|(name, ip)| InterfaceAddress {
        name: name.into(),
        ip: ip.parse().unwrap(),
        index: None,
    })
    .collect();
    let udp = DualUdp::bind_with_inventory(
        0,
        NetworkInventory {
            local,
            ..Default::default()
        },
    )?;
    let (v4, v6) = udp.buffers();
    eprintln!("IPv4 UDP buffers: {v4:?}, IPv6 UDP buffers: {v6:?}");
    for report in [v4, v6] {
        assert!([4_194_304, 2_097_152, 1_048_576].contains(&report.receive_requested));
        assert!(report.receive_actual > 0 && report.send_actual > 0);
    }
    let port = udp.local_port()?;
    let clat = "192.0.0.7".parse::<IpAddr>()?;
    assert!(udp.inventory().local.iter().any(|item| item.ip == clat));
    let advertised = udp.inventory().candidates(port);
    assert!(!advertised
        .lan_v4
        .iter()
        .any(|addr| IpAddr::from(*addr.ip()) == clat));
    assert_eq!(advertised.usb_v4.len(), 2);
    assert_eq!(advertised.mesh_ips.len(), 2);
    assert_eq!(advertised.global_v6.len(), 1);
    for addr in [
        SocketAddr::from((LOOPBACK, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ] {
        udp.send_to(b"both families", addr).await?;
        let mut received = [0; 64];
        let (count, source) =
            timeout(Duration::from_secs(1), udp.recv_from(&mut received)).await??;
        assert_eq!(source, addr);
        assert_eq!(&received[..count], b"both families");
    }
    Ok(())
}

fn loopback_candidate(port: u16) -> std::net::SocketAddrV4 {
    std::net::SocketAddrV4::new(LOOPBACK, port)
}

async fn nat_simulated_round(
    round: u64,
    sequential: bool,
    extra_wave: Option<(Duration, Duration)>,
) -> Result<bool> {
    use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
    use std::collections::HashMap;

    let cone_udp = Arc::new(DualUdp::bind_with_inventory(
        0,
        NetworkInventory::default(),
    )?);
    let symmetric_udp = Arc::new(DualUdp::bind_with_inventory(
        0,
        NetworkInventory::default(),
    )?);
    let cone_addr: SocketAddr = loopback_candidate(cone_udp.local_port()?).into();
    let gateway = Arc::new(UdpSocket::bind((LOOPBACK, 0)).await?);

    // A separate public socket represents each target-dependent NAT4 mapping.
    // NAT3 forwards inbound only after its own outgoing UDP opened that port.
    let mut ports: Vec<_> = if sequential {
        let base = 6000 + ((round * 2017) % 49_000) as u16;
        (base..base + SYMMETRIC_SOCKET_COUNT as u16).collect()
    } else {
        let mut ports: Vec<_> = (1024..=u16::MAX).collect();
        ports.shuffle(&mut StdRng::seed_from_u64(round));
        ports
    };
    let mut public = Vec::new();
    for port in ports.drain(..) {
        if let Ok(socket) = UdpSocket::bind((LOOPBACK, port)).await {
            public.push(Arc::new(socket));
        } else if sequential {
            // Avoid unrelated services occupying a port in the synthetic contiguous block.
            return Box::pin(nat_simulated_round(round + 32, true, extra_wave)).await;
        }
        if public.len() == SYMMETRIC_SOCKET_COUNT {
            break;
        }
    }
    assert_eq!(public.len(), SYMMETRIC_SOCKET_COUNT);
    let mut local = Vec::new();
    for _ in 0..SYMMETRIC_SOCKET_COUNT {
        local.push(Arc::new(UdpSocket::bind((LOOPBACK, 0)).await?));
    }
    let addresses: Vec<_> = local
        .iter()
        .map(|sock| sock.local_addr().unwrap())
        .collect();
    let weak: Vec<Weak<UdpSocket>> = local.iter().map(Arc::downgrade).collect();
    let opened: Vec<_> = (0..SYMMETRIC_SOCKET_COUNT)
        .map(|_| Arc::new(AtomicBool::new(false)))
        .collect();
    let reverse: HashMap<_, _> = addresses
        .iter()
        .copied()
        .zip(public.iter().cloned().zip(opened.iter().cloned()))
        .collect();
    let mut actors = tokio::task::JoinSet::new();
    for ((public, opened), local_addr) in public
        .into_iter()
        .zip(opened)
        .zip(addresses.iter().copied())
    {
        let gateway = gateway.clone();
        actors.spawn(async move {
            let mut bytes = [0; 256];
            while let Ok((count, addr)) = public.recv_from(&mut bytes).await {
                if addr == cone_addr {
                    opened.store(true, Ordering::Release);
                    let _ = gateway.send_to(&bytes[..count], local_addr).await;
                }
            }
        });
    }
    let ingress = gateway.clone();
    actors.spawn(async move {
        let mut bytes = [0; 256];
        while let Ok((count, addr)) = ingress.recv_from(&mut bytes).await {
            if let Some((public, opened)) = reverse.get(&addr) {
                if opened.load(Ordering::Acquire) {
                    let _ = public.send_to(&bytes[..count], cone_addr).await;
                }
            }
        }
    });

    let auth = PunchAuthenticator::new([7; 32], [11; 16]);
    let cone = PunchCoordinator {
        udp: cone_udp,
        auth: auth.clone(),
        controller: false,
        local_mapping: Mapping::Cone,
        peer_mapping: Mapping::Symmetric,
    };
    let symmetric = PunchCoordinator {
        udp: symmetric_udp,
        auth,
        controller: true,
        local_mapping: Mapping::Symmetric,
        peer_mapping: Mapping::Cone,
    };
    let cone_sees = Candidates {
        srflx_v4: vec![loopback_candidate(1)],
        ..Default::default()
    };
    let symmetric_sees = Candidates {
        srflx_v4: vec![loopback_candidate(gateway.local_addr()?.port())],
        ..Default::default()
    };
    let mut socket_factory = local.into_iter();
    let (left, right) = tokio::join!(
        cone.run_with_sockets(
            &cone_sees,
            extra_wave,
            || unreachable!("cone uses its persistent socket"),
            StdRng::seed_from_u64(round + 0x5354_5241_5441),
        ),
        symmetric.run_with_sockets(
            &symmetric_sees,
            extra_wave,
            || Ok(socket_factory.next().unwrap()),
            rand::rngs::OsRng,
        ),
    );
    let Some(left) = left else {
        return Ok(false);
    };
    let Some(right) = right else {
        return Ok(false);
    };
    assert_eq!(left.kind, DirectKind::Birthday);
    assert_eq!(right.kind, DirectKind::Birthday);
    assert_eq!(
        weak.iter().filter(|sock| sock.strong_count() > 0).count(),
        1
    );
    let winning_addr = right.winning_socket().local_addr()?;
    for released in addresses.into_iter().filter(|addr| *addr != winning_addr) {
        drop(
            UdpSocket::bind(released)
                .await
                .context("losing NAT socket was not released")?,
        );
    }
    right.send(b"media").await?;
    let mut bytes = [0; 256];
    timeout(Duration::from_secs(1), async {
        loop {
            let n = left.recv(&mut bytes).await.unwrap();
            if &bytes[..n] == b"media" {
                break;
            }
        }
    })
    .await?;
    Ok(true)
}

#[tokio::test]
async fn nat3_to_nat4_loopback_with_sequential_and_random_mapping() -> Result<()> {
    let mut sequential = 0;
    let mut random_two = 0;
    let mut random_three = 0;
    for round in 0..20 {
        sequential += usize::from(nat_simulated_round(round, true, None).await?);
        random_two += usize::from(nat_simulated_round(round, false, None).await?);
        random_three += usize::from(
            nat_simulated_round(
                round,
                false,
                Some((Duration::from_millis(480), Duration::from_millis(520))),
            )
            .await?,
        );
    }
    eprintln!("NAT3/NAT4 sequential: {sequential}/20; random two waves: {random_two}/20; random three waves: {random_three}/20");
    assert_eq!(sequential, 20);
    assert!(random_two >= 16, "random two waves: {random_two}/20");
    assert!(random_three >= 19, "random three waves: {random_three}/20");
    Ok(())
}

use lumadesk_proto::turn::*;
use std::sync::atomic::AtomicUsize;
use strata_core::v5::relay::{
    HotUpgradeController, MigratingRoute, TurnNode, TurnProtocol, TurnTransportRace,
    DIRECT_PROTECTION, UPGRADE_INTERVAL,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::watch,
};

#[derive(Default)]
struct TurnCounters {
    allocate: AtomicUsize,
    bind: AtomicUsize,
    indication: AtomicUsize,
    release: AtomicUsize,
    refresh: AtomicUsize,
}

const MOCK_USER: &str = "user";
const MOCK_REALM: &str = "mock";
const MOCK_PASSWORD: &str = "password";
const MOCK_PEER: u16 = 4981;

fn stun_attr(buf: &mut Vec<u8>, kind: u16, value: &[u8]) {
    buf.extend(kind.to_be_bytes());
    buf.extend((value.len() as u16).to_be_bytes());
    buf.extend(value);
    buf.resize((buf.len() + 3) & !3, 0);
}

fn mock_attr(mut fields: &[u8], wanted: u16) -> &[u8] {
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

fn mock_turn_reply(input: &[u8], count: &TurnCounters) -> Vec<u8> {
    let mut output = vec![0; 20];
    output[4..20].copy_from_slice(&input[4..20]);
    let request = u16::from_be_bytes([input[0], input[1]]);
    let fields = &input[20..];
    let authenticated = !mock_attr(fields, 0x0008).is_empty() && request != MSG_CHANNEL_BIND_REQ;
    let xor_v4 = |port: u16| {
        let mut bytes = [0; 8];
        bytes[1] = 1;
        bytes[2..4].copy_from_slice(&(port ^ 0x2112u16).to_be_bytes());
        for (i, (left, right)) in [127, 0, 0, 1].into_iter().zip(STUN_MAGIC_BYTES).enumerate() {
            bytes[4 + i] = left ^ right;
        }
        bytes
    };
    let lifetime = 2u32.to_be_bytes();
    let response = match request {
        MSG_ALLOCATE_REQ if !authenticated => {
            count.allocate.fetch_add(1, Ordering::Relaxed);
            stun_attr(&mut output, 0x0009, &[0, 0, 4, 1]);
            stun_attr(&mut output, 0x0014, MOCK_REALM.as_bytes());
            stun_attr(&mut output, 0x0015, b"mock-nonce");
            MSG_ALLOCATE_ERR
        }
        MSG_ALLOCATE_REQ => {
            stun_attr(&mut output, 0x0016, &xor_v4(4990));
            stun_attr(&mut output, 0x000d, &lifetime);
            MSG_ALLOCATE_OK
        }
        MSG_REFRESH_REQ => {
            if mock_attr(fields, 0x000d) == [0; 4] {
                count.release.fetch_add(1, Ordering::Relaxed);
                stun_attr(&mut output, 0x000d, &[0; 4]);
            } else {
                count.refresh.fetch_add(1, Ordering::Relaxed);
                stun_attr(&mut output, 0x000d, &lifetime);
            }
            MSG_REFRESH_OK
        }
        MSG_CREATE_PERM_REQ => MSG_CREATE_PERM_OK,
        MSG_CHANNEL_BIND_REQ => {
            count.bind.fetch_add(1, Ordering::Relaxed);
            stun_attr(&mut output, 0x0009, &[0, 0, 4, 0]);
            MSG_CHANNEL_BIND_ERR
        }
        MSG_SEND_IND => {
            count.indication.fetch_add(1, Ordering::Relaxed);
            stun_attr(&mut output, 0x0012, &xor_v4(MOCK_PEER));
            stun_attr(&mut output, 0x0013, mock_attr(fields, 0x0013));
            MSG_DATA_IND
        }
        _ => panic!("unexpected TURN message {request:x}"),
    };
    output[..2].copy_from_slice(&response.to_be_bytes());
    let len = output.len() - 20 + if authenticated { 24 } else { 0 };
    output[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    if authenticated {
        let key = compute_turn_ha1(MOCK_USER, MOCK_REALM, MOCK_PASSWORD);
        let integrity = hmac_sha1(&key, &output);
        stun_attr(&mut output, 0x0008, &integrity);
    }
    output
}

async fn punch_lan_pair() -> Result<(
    strata_core::v5::nat::DirectPath,
    strata_core::v5::nat::DirectPath,
)> {
    let first = Arc::new(DualUdp::bind_with_inventory(
        0,
        NetworkInventory::default(),
    )?);
    let second = Arc::new(DualUdp::bind_with_inventory(
        0,
        NetworkInventory::default(),
    )?);
    let first_candidates = Candidates {
        lan_v4: vec![loopback_candidate(first.local_port()?)],
        ..Default::default()
    };
    let second_candidates = Candidates {
        lan_v4: vec![loopback_candidate(second.local_port()?)],
        ..Default::default()
    };
    let auth = PunchAuthenticator::new([17; 32], [23; 16]);
    let first = PunchCoordinator {
        udp: first,
        auth: auth.clone(),
        controller: true,
        local_mapping: Mapping::Cone,
        peer_mapping: Mapping::Cone,
    };
    let second = PunchCoordinator {
        udp: second,
        auth,
        controller: false,
        local_mapping: Mapping::Cone,
        peer_mapping: Mapping::Cone,
    };
    let (left_out, left) = watch::channel(None);
    let (right_out, right) = watch::channel(None);
    let started = Clock::now() - UPGRADE_INTERVAL;
    let jitter = Duration::from_millis(100);
    let budget = Duration::from_secs(1);
    timeout(Duration::from_secs(3), async {
        tokio::try_join!(
            HotUpgradeController::new(started, jitter).run_coordinated(
                &first,
                &second_candidates,
                budget,
                left_out
            ),
            HotUpgradeController::new(started, jitter).run_coordinated(
                &second,
                &first_candidates,
                budget,
                right_out
            ),
        )
    })
    .await??;
    let left = left
        .borrow()
        .clone()
        .context("missing controller upgrade event")?;
    let right = right
        .borrow()
        .clone()
        .context("missing host upgrade event")?;
    Ok((left, right))
}

#[tokio::test]
async fn turn_udp_tcp_channelbind_downgrade_and_hot_upgrade() -> Result<()> {
    let udp = UdpSocket::bind((LOOPBACK, 0)).await?;
    let tcp = TcpListener::bind((LOOPBACK, 0)).await?;
    let node = TurnNode {
        host: LOOPBACK.to_string(),
        username: MOCK_USER.into(),
        password: MOCK_PASSWORD.into(),
        udp_port: udp.local_addr()?.port(),
        tcp_port: tcp.local_addr()?.port(),
        tls_port: 0,
    };
    let udp_count = Arc::new(TurnCounters::default());
    let tcp_count = Arc::new(TurnCounters::default());
    let mut mock_servers = tokio::task::JoinSet::new();
    let count = udp_count.clone();
    mock_servers.spawn(async move {
        let mut bytes = [0; 2048];
        while let Ok((length, addr)) = udp.recv_from(&mut bytes).await {
            let response = mock_turn_reply(&bytes[..length], &count);
            // Adds deterministic RTT and still allows all probes to finish in the test budget.
            tokio::time::sleep(Duration::from_millis(3)).await;
            let _ = udp.send_to(&response, addr).await;
        }
    });
    let count = tcp_count.clone();
    mock_servers.spawn(async move {
        while let Ok((mut stream, _)) = tcp.accept().await {
            let mut buffered = Vec::new();
            let mut bytes = [0; 2048];
            loop {
                let Ok(length) = stream.read(&mut bytes).await else {
                    break;
                };
                if length == 0 {
                    break;
                }
                buffered.extend_from_slice(&bytes[..length]);
                while let Some((frame, consumed)) = extract_turn_tcp_frame(&buffered) {
                    buffered.drain(..consumed);
                    let reply = mock_turn_reply(&frame, &count);
                    if stream.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let race = TurnTransportRace {
        custom: Some(node),
        cloudflare: None,
        transaction_timeout: Duration::from_millis(600),
    };
    let started = Clock::now();
    let allocate = race.activate(started);
    tokio::pin!(allocate);
    assert!(timeout(Duration::from_millis(25), &mut allocate)
        .await
        .is_err());
    assert_eq!(udp_count.allocate.load(Ordering::Relaxed), 0);
    assert_eq!(tcp_count.allocate.load(Ordering::Relaxed), 0);
    let allocation = allocate.await?;
    assert!(started.elapsed() >= DIRECT_PROTECTION);
    assert_eq!(allocation.measurement.protocol, TurnProtocol::Tcp);
    assert_eq!(allocation.measurement.loss_pct(), 0.0);
    assert_eq!(udp_count.allocate.load(Ordering::Relaxed), 1);
    assert_eq!(tcp_count.allocate.load(Ordering::Relaxed), 1);
    let relay = allocation
        .attach(loopback_candidate(MOCK_PEER).into())
        .await?;
    assert!(relay.channel_bind_disabled());
    let mut route = MigratingRoute::new(relay);

    for index in 0..32 {
        route.send(vec![index]).await?;
    }
    let (path, remote) = punch_lan_pair().await?;
    route.switch(path);
    for index in 0..32 {
        assert_eq!(
            timeout(Duration::from_secs(1), route.recv()).await??,
            [index]
        );
    }
    route.send(b"direct-first".to_vec()).await?;
    let mut buffer = [0; 256];
    timeout(Duration::from_secs(1), async {
        loop {
            let received = remote.recv(&mut buffer).await.unwrap();
            if &buffer[..received] == b"direct-first" {
                break;
            }
        }
    })
    .await?;
    timeout(Duration::from_secs(2), async {
        while tcp_count.refresh.load(Ordering::Relaxed) <= 20 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    assert_eq!(tcp_count.bind.load(Ordering::Relaxed), 1);
    assert_eq!(tcp_count.indication.load(Ordering::Relaxed), 32);
    route.release_drained_relay()?;
    timeout(Duration::from_secs(1), async {
        while tcp_count.release.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn stun_pool_classifies_mapping_and_same_target_stride() -> Result<()> {
    use strata_core::v5::nat::probe_nat;

    let udp = DualUdp::bind_with_inventory(0, NetworkInventory::default())?;
    let main_port = udp.local_port()?;
    let mut responders = tokio::task::JoinSet::new();
    let mut servers = Vec::new();
    for index in 0..3u16 {
        let server = UdpSocket::bind((LOOPBACK, 0)).await?;
        servers.push(server.local_addr()?);
        responders.spawn(async move {
            let mut buffer = [0; 256];
            let mut alternate = 0u16;
            while let Ok((len, from)) = server.recv_from(&mut buffer).await {
                if len != 20 {
                    continue;
                }
                let assigned_port = 20_000
                    + index * 1000
                    + if from.port() == main_port {
                        0
                    } else {
                        alternate += 1;
                        alternate
                    };
                let mut response = vec![0x01, 0x01, 0, 12];
                response.extend(&buffer[4..20]);
                let mut mapping = [0, 1, 0, 0, 203, 0, 113, 11];
                mapping[2..4].copy_from_slice(&assigned_port.to_be_bytes());
                stun_attr(&mut response, 0x0001, &mapping);
                let _ = server.send_to(&response, from).await;
            }
        });
    }
    let measured = probe_nat(&udp, &servers, Duration::from_secs(1)).await;
    assert_eq!(measured.samples.len(), 3);
    let profile = measured.profile.context("missing NAT profile")?;
    assert_eq!(profile.mapping, Mapping::Symmetric);
    assert_eq!(profile.port_stride, Some(1));
    Ok(())
}

#[test]
fn mdns_metadata_recognizes_v5_and_legacy_records() -> Result<()> {
    use std::collections::BTreeMap;
    use strata_core::v5::lan::{
        DiscoveryIdentity, DiscoveryMetadata, DiscoveryRecord, LEGACY_MDNS_SERVICE, MDNS_SERVICE,
    };

    let data = DiscoveryMetadata {
        device_id: "device".into(),
        identity_key: [11; 32],
    };
    let resolved = DiscoveryRecord::from_resolved(
        MDNS_SERVICE,
        "Strata".into(),
        47990,
        [IpAddr::from(LOOPBACK)],
        &data.encode_txt(),
    )?;
    assert_eq!(resolved.metadata, DiscoveryIdentity::V5(data));
    assert_eq!(resolved.addresses, [SocketAddr::from((LOOPBACK, 47990))]);
    let legacy = DiscoveryRecord::from_resolved(
        LEGACY_MDNS_SERVICE,
        "Legacy".into(),
        47990,
        [IpAddr::from(LOOPBACK)],
        &BTreeMap::from([("host_id".into(), "legacy-host".into())]),
    )?;
    assert!(
        matches!(legacy.metadata, DiscoveryIdentity::Legacy { host_id, .. } if host_id == "legacy-host")
    );
    Ok(())
}

#[test]
fn headless_heartbeat_is_bidirectional_and_every_eight_seconds() -> Result<()> {
    let (mut left, mut right) = establish(StreamMode::Headless, Route::Wan)?;
    let start = Instant::now();
    for _ in 0..2 {
        let (source, dest) = (&mut left, &mut right);
        let ping = source
            .poll_heartbeat(start)?
            .context("initial heartbeat missing")?;
        assert!(source
            .poll_heartbeat(start + Duration::from_secs(7))?
            .is_none());
        let Received::Realtime(UdpChannel::UdpPing, bytes) = dest.receive(&ping)? else {
            panic!("expected encrypted ping");
        };
        assert_eq!(bytes.len(), 16);
        let pong = dest.reply_heartbeat(&bytes)?;
        let Received::Realtime(UdpChannel::UdpPong, bytes) = source.receive(&pong)? else {
            panic!("expected encrypted pong");
        };
        let rtt = Duration::from_millis(4);
        assert_eq!(source.heartbeat_rtt(&bytes, start + rtt), Some(rtt));
        assert!(source
            .poll_heartbeat(start + Duration::from_secs(8))?
            .is_some());
        std::mem::swap(&mut left, &mut right);
    }
    Ok(())
}

use lumadesk_proto::media::{CursorPosPacket, UdpEnvelopeHeader, VideoCodecId};
use strata_core::v5::{
    pacer::{PacedPacket, Pacer, PacketClass, MAX_BURST_BYTES},
    session::{CursorShape, VideoFrame, VideoMetadata, FULL_RANGE, HDR10, KEYFRAME, YUV444},
};

fn test_frame(id: u32, size: usize, flags: u8) -> VideoFrame {
    VideoFrame {
        metadata: VideoMetadata {
            frame_id: id,
            pts_us: 63_395_001 + u64::from(id) * 8_333,
            codec: VideoCodecId::Hevc,
            width: 3840,
            height: 2160,
            flags,
        },
        bytes: (0..size)
            .map(|index| (index.wrapping_mul(53).wrapping_add(index / 19)) as u8)
            .collect(),
    }
}

fn channel(bytes: &[u8]) -> UdpChannel {
    UdpEnvelopeHeader::from_bytes(bytes).unwrap().channel
}

#[test]
fn media_e_fec_loss_nacks_and_rfi() -> Result<()> {
    use rand::{rngs::StdRng, seq::IteratorRandom, SeedableRng};
    for (route, loss_pct) in [(Route::Lan, 5), (Route::Wan, 15)] {
        let (mut host, mut client) = establish(StreamMode::Stream, route)?;
        let start = Instant::now();
        if loss_pct == 15 {
            // Observe eight genuine FEC repairs and carry the receiver's loss report to the sender.
            let warm = test_frame(1, 70_000, KEYFRAME);
            for (index, bytes) in host.packetize_video(&warm)?.into_iter().enumerate() {
                if (1..=8).contains(&index) {
                    continue;
                }
                client.receive_at(&bytes, start)?;
            }
            let feedback = client.poll_runtime(start + Duration::from_millis(501), 0, 0)?;
            assert_eq!(
                feedback
                    .telemetry
                    .context("warm-up telemetry missing")?
                    .fec_recovered,
                8
            );
            for packet in feedback.datagrams {
                host.ingest(&packet.bytes, start + Duration::from_millis(502))?;
            }
            assert!((host.fec_ratio() - 0.20).abs() < 0.0001);
        }
        let data_shards = if loss_pct == 15 { 50 } else { 57 };
        let frame = test_frame(
            if loss_pct == 15 { 2 } else { 1 },
            route.video_payload_capacity() * data_shards,
            KEYFRAME,
        );
        let packets = host.packetize_video(&frame)?;
        let dropped = (packets.len() * loss_pct as usize + 50) / 100;
        let missing: std::collections::HashSet<_> = (0..packets.len())
            .choose_multiple(&mut StdRng::seed_from_u64(42), dropped)
            .into_iter()
            .collect();
        let mut decoded = None;
        for (index, packet) in packets.iter().enumerate() {
            if missing.contains(&index) {
                continue;
            }
            if let Received::Video(frame) =
                client.receive_at(packet, start + Duration::from_millis(505))?
            {
                decoded = Some(frame);
            }
        }
        assert_eq!(decoded, Some(frame));
        let report = client
            .poll_runtime(start + Duration::from_millis(1010), 0, 0)?
            .telemetry
            .context("FEC telemetry missing")?;
        let recovered = report.fec_recovered - if loss_pct == 15 { 8 } else { 0 };
        eprintln!("E {loss_pct}%: dropped {dropped}/{} datagrams, FEC rebuilt {recovered} data shards, NACK {}, RFI {}",
            packets.len(), report.nack_sent, report.rfi_sent);
        assert!(recovered > 0);
        assert_eq!((report.nack_sent, report.rfi_sent), (0, 0));
    }

    let (mut host, mut client) = establish(StreamMode::Stream, Route::Wan)?;
    let start = Instant::now();
    client.record_rtt(Duration::from_millis(20));
    for packet in host.packetize_video(&test_frame(1, 600, KEYFRAME))? {
        client.receive_at(&packet, start)?;
    }
    let incomplete = host.packetize_video(&test_frame(2, 8000, 0))?;
    client.receive_at(&incomplete[0], start)?;
    client.receive_at(&incomplete[2], start)?;
    let poll = |session: &mut Session, after| {
        session.poll_runtime(start + Duration::from_millis(after), 0, 0)
    };
    let at5 = poll(&mut client, 5)?;
    assert!(!at5
        .datagrams
        .iter()
        .any(|packet| channel(&packet.bytes) == UdpChannel::NackBitmap));
    for time in [6, 26] {
        let sent = poll(&mut client, time)?;
        let nacks: Vec<_> = sent
            .datagrams
            .iter()
            .filter(|packet| channel(&packet.bytes) == UdpChannel::NackBitmap)
            .collect();
        assert_eq!(nacks.len(), 1, "expected NACK at {time}ms");
        host.receive_at(&nacks[0].bytes, start + Duration::from_millis(time))?;
        let repair = poll(&mut host, time)?;
        assert!(repair
            .datagrams
            .iter()
            .any(|packet| packet.class == PacketClass::VideoRepair));
    }
    assert!(poll(&mut client, 39)?.datagrams.is_empty());
    let exhausted = poll(&mut client, 40)?;
    let signals: Vec<_> = exhausted
        .datagrams
        .iter()
        .filter(|packet| channel(&packet.bytes) == UdpChannel::KeyframeReq)
        .collect();
    assert_eq!(signals.len(), 1);
    let Received::Rfi(request) = host.receive(&signals[0].bytes)? else {
        panic!("expected encoder RFI event");
    };
    assert_eq!(request.last_good_frame_id, Some(1));
    let report = poll(&mut client, 501)?
        .telemetry
        .context("RFI report missing")?;
    assert_eq!((report.nack_sent, report.rfi_sent), (2, 1));
    eprintln!("E unrecoverable: NACK at 6ms and 26ms, RFI at 40ms (2× measured RTT sample), last good frame 1");
    let resumed = test_frame(3, 600, 0);
    let output = host.packetize_rfi_video(&resumed, request)?;
    assert!(matches!(
        client.receive_at(&output[0], start + Duration::from_millis(502))?,
        Received::Video(frame) if frame == resumed
    ));

    let (mut host, mut client) = establish(StreamMode::Stream, Route::Wan)?;
    let damaged = host.packetize_video(&test_frame(1, 8000, 0))?;
    client.receive_at(&damaged[0], start)?;
    let replacement = test_frame(2, 500, 0);
    let first = host.packetize_video(&replacement)?.remove(0);
    assert!(matches!(
        client.receive_at(&first, start + Duration::from_millis(1))?,
        Received::Pending
    ));
    let fast = poll(&mut client, 1)?;
    let rfi = fast
        .datagrams
        .iter()
        .find(|packet| channel(&packet.bytes) == UdpChannel::KeyframeReq)
        .context("expected immediate IDR fallback")?;
    assert!(
        matches!(host.receive(&rfi.bytes)?, Received::Rfi(request) if request.last_good_frame_id.is_none())
    );
    Ok(())
}

#[test]
fn media_g_rfc2198_mic_cursor_and_video_metadata() -> Result<()> {
    use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
    let (mut sender, mut receiver) = establish(StreamMode::Stream, Route::Wan)?;
    let mut random_pairs: Vec<_> = (1..49).collect();
    random_pairs.shuffle(&mut StdRng::seed_from_u64(240));
    let losses: std::collections::HashSet<_> =
        random_pairs[..10].iter().map(|pair| pair * 2).collect();
    let mut audio = Vec::new();
    for index in 0..100 {
        let samples = vec![index as u8, 0x91, 0x2d];
        let packet = sender.send_opus(index as u32 * 480, &samples)?;
        if losses.contains(&index) {
            continue;
        }
        let Received::Audio(frames) = receiver.receive(&packet)? else {
            panic!("expected audio");
        };
        audio.extend(frames);
    }
    assert_eq!(audio.len(), 100);
    for (index, frame) in audio.iter().enumerate() {
        assert_eq!(frame.sequence, index as u64 + 1);
        assert_eq!(frame.timestamp_48khz, index as u32 * 480);
        assert_eq!(frame.opus, [index as u8, 0x91, 0x2d]);
    }
    // Consecutive losses demonstrate the one-packet history limit.
    let _lost_one = sender.send_opus(100 * 480, b"one")?;
    let _lost_two = sender.send_opus(101 * 480, b"two")?;
    let next = sender.send_opus(102 * 480, b"three")?;
    assert!(matches!(receiver.receive(&next)?, Received::Audio(frames)
        if frames.iter().map(|frame| frame.opus.as_slice()).collect::<Vec<_>>() == [b"two".as_slice(), b"three"]));

    let microphone = [0xF8, 0x00, 0xFF, 0xFE, 0x00];
    assert!(
        matches!(sender.receive(&receiver.send_microphone(&microphone)?)?,
        Received::Realtime(UdpChannel::Microphone, bytes) if bytes == microphone)
    );
    for seq in 0..240 {
        let cursor = CursorPosPacket {
            cursor_seq: seq,
            shape_id: 3,
            x_norm: seq as u16,
            y_norm: 12_345,
        };
        assert!(
            matches!(receiver.receive(&sender.send_cursor(cursor)?)?, Received::Cursor(read) if read == cursor)
        );
    }
    let shape = CursorShape {
        id: 3,
        width: 128,
        height: 128,
        hotspot_x: 33,
        hotspot_y: 18,
        rgba_deflate: vec![21; 3141],
    };
    let mut loaded = None;
    for packet in sender.send_cursor_shape(&shape)?.iter().rev() {
        if let Received::CursorShape(received) = receiver.receive(packet)? {
            loaded = Some(received);
        }
    }
    assert_eq!(loaded, Some(shape));
    let video = test_frame(1000, 4500, KEYFRAME | HDR10 | YUV444 | FULL_RANGE);
    let mut loaded = None;
    for packet in sender.packetize_video(&video)? {
        if let Received::Video(frame) = receiver.receive(&packet)? {
            loaded = Some(frame);
        }
    }
    assert_eq!(loaded, Some(video));
    Ok(())
}

#[test]
fn media_h_mtu_refragmentation_telemetry_and_headless() -> Result<()> {
    let (mut sender, mut receiver) = establish(StreamMode::Stream, Route::Lan)?;
    let mut next = Instant::now();
    let big = vec![0x6a; 512 * 1024];
    // Assign wide ARQ chunks on LAN, then shrink the route before their first send.
    sender.queue_reliable(ReliableStream::Bulk, &big);
    for (id, route) in [Route::Relay, Route::Wan, Route::Lan]
        .into_iter()
        .enumerate()
    {
        sender.set_route_at(route, next);
        receiver.set_route_at(route, next);
        // Measure transport RTT using an authenticated echo and controlled loopback clock.
        let ping = sender
            .poll_heartbeat(next)?
            .context("route keepalive missing")?;
        receiver.ingest(&ping, next + Duration::from_millis(1))?;
        let reverse = receiver.poll_runtime(next + Duration::from_millis(1), 0, 0)?;
        for packet in reverse.datagrams {
            sender.ingest(&packet.bytes, next + Duration::from_millis(2))?;
        }
        let reverse = sender.poll_runtime(next + Duration::from_millis(2), 0, 0)?;
        for packet in reverse.datagrams {
            receiver.ingest(&packet.bytes, next + Duration::from_millis(3))?;
        }
        next += Duration::from_millis(30);
        let frame = test_frame(id as u32 + 1, 146_000, KEYFRAME);
        let packets = sender.packetize_video(&frame)?;
        let mut loaded = None;
        for (index, bytes) in packets.iter().enumerate() {
            assert!(bytes.len() <= route.mtu());
            if index == 2 {
                continue;
            }
            if let Received::Video(frame) = receiver.receive_at(bytes, next)? {
                loaded = Some(frame);
            }
        }
        assert_eq!(loaded, Some(frame));

        if id != 0 {
            sender.queue_reliable(ReliableStream::Bulk, &big);
        }
        let mut recovered = None;
        for _ in 0..300 {
            let out = sender.poll_runtime(next, route.mtu(), MAX_BURST_BYTES)?;
            let bulk_wire: usize = out
                .datagrams
                .iter()
                .filter(|d| d.class == PacketClass::Bulk)
                .map(|d| d.bytes.len())
                .sum();
            assert!(bulk_wire <= MAX_BURST_BYTES);
            for packet in out.datagrams {
                assert!(packet.bytes.len() <= route.mtu());
                if let Received::Reliable(ReliableStream::Bulk, mut chunks) =
                    receiver.ingest(&packet.bytes, next)?
                {
                    if !chunks.is_empty() {
                        recovered = chunks.pop();
                    }
                }
            }
            for packet in receiver.poll_reliable(ReliableStream::Bulk, next, 0)? {
                assert!(packet.len() <= route.mtu());
                sender.receive_at(&packet, next)?;
            }
            if recovered.is_some() {
                break;
            }
        }
        assert_eq!(recovered, Some(big.clone()));
        let reports = receiver.poll_runtime(next + Duration::from_millis(600), 0, 0)?;
        let report = reports.telemetry.context("media telemetry missing")?;
        assert_eq!(report.route, route);
        assert!(
            report.fps > 0.0
                && report.bitrate_kbps > 0.0
                && report.rtt_ms.is_some_and(|value| value > 0.0)
        );
        assert!(report.fec_recovered > 0);
        assert_eq!(
            (report.codec, report.width, report.height),
            (Some(VideoCodecId::Hevc), Some(3840), Some(2160))
        );
        eprintln!("H {route:?}: MTU {}, decoded FPS {:.2}, received kbps {:.2}, RTT {:?} ms, FEC-recovered {}",
            route.mtu(), report.fps, report.bitrate_kbps, report.rtt_ms, report.fec_recovered);
        next += Duration::from_secs(10);
    }
    headless_terminal_and_bulk_survive_video_rejection()?;
    let (mut headless, _) = establish(StreamMode::Headless, Route::Relay)?;
    assert!(headless
        .packetize_video(&test_frame(1, 100, KEYFRAME))
        .is_err());
    assert!(headless
        .poll_runtime(Instant::now(), 1000, 1000)?
        .datagrams
        .iter()
        .all(|packet| channel(&packet.bytes) != UdpChannel::Video));
    Ok(())
}

#[test]
fn media_i_pacer_thread_overwrite_priority_and_smoothing() -> Result<()> {
    use std::sync::mpsc;
    let mut timer = strata_core::v5::pacer::HighResFrameTimer::new(120)?;
    let first = timer.wait_next();
    let second = timer.wait_next();
    assert!(first < second && second <= Instant::now());
    let (ready, waiting) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let (output, frames) = mpsc::channel();
    let pacer = Pacer::spawn(1180, 8_000, 0, move |packet| {
        assert_eq!(std::thread::current().name(), Some("strata-udp-pacer"));
        if packet.bytes == [1] {
            ready.send(()).unwrap();
            hold.recv_timeout(Duration::from_secs(2)).unwrap();
            return Ok(());
        }
        output
            .send((
                Instant::now(),
                packet.class,
                packet.bytes[0],
                packet.bytes.len(),
            ))
            .unwrap();
        Ok(())
    })?;
    let tx = pacer.sender();
    tx.try_send(PacedPacket {
        class: PacketClass::Realtime,
        bytes: vec![1],
    })
    .map_err(|_| anyhow::anyhow!("initial pacer queue closed"))?;
    waiting.recv_timeout(Duration::from_secs(1))?;
    tx.publish_video(vec![vec![2; 1000]; 30])?;
    tx.publish_video(vec![vec![3; 1000]; 24])?;
    tx.try_send(PacedPacket {
        class: PacketClass::Realtime,
        bytes: vec![9],
    })
    .map_err(|_| anyhow::anyhow!("realtime pacer queue closed"))?;
    release.send(())?;
    let (_, class, marker, _) = frames.recv_timeout(Duration::from_secs(1))?;
    assert_eq!((class, marker), (PacketClass::Realtime, 9));
    let mut captures = Vec::new();
    for _ in 0..24 {
        let (time, class, marker, len) = frames.recv_timeout(Duration::from_secs(2))?;
        assert_eq!((class, marker), (PacketClass::Video, 3));
        captures.push((time, len));
    }
    let mut maximum_burst = 0;
    for (at, _) in &captures {
        let bytes: usize = captures
            .iter()
            .filter(|(other, _)| {
                *other >= *at && other.saturating_duration_since(*at) < Duration::from_millis(1)
            })
            .map(|(_, len)| len)
            .sum();
        maximum_burst = maximum_burst.max(bytes);
    }
    let span = captures.last().unwrap().0 - captures[0].0;
    assert!(maximum_burst <= MAX_BURST_BYTES && span >= Duration::from_millis(22));
    assert_eq!(tx.stats().replaced_frames, 1);
    assert!(frames.recv_timeout(Duration::from_millis(20)).is_err());
    eprintln!("I 24 shaped datagrams, maximum 1ms burst {maximum_burst} bytes, span {span:?}");
    Ok(())
}

const QOS_MESSAGES: usize = 100;
const QOS_PERIOD: Duration = Duration::from_micros(4_167);

async fn measure_qos(bulk_bytes: usize) -> Result<(Duration, usize)> {
    use std::sync::Mutex;

    let (mut host, mut client) = establish(StreamMode::Headless, Route::Wan)?;
    let raw = std::net::UdpSocket::bind((LOOPBACK, 0))?;
    raw.set_nonblocking(true)?;
    let ack_reader = UdpSocket::from_std(raw.try_clone()?)?;
    let remote = UdpSocket::bind((LOOPBACK, 0)).await?;
    let destination = remote.local_addr()?;
    let source = raw.local_addr()?;
    let pacer = Pacer::spawn(Route::Wan.mtu(), 48_000, 40_000, move |packet| {
        raw.send_to(&packet.bytes, destination)?;
        Ok(())
    })?;
    let tx = pacer.sender();
    let submitted = Arc::new(Mutex::new([None::<Instant>; QOS_MESSAGES]));
    let timestamps = submitted.clone();
    let mut reader = tokio::spawn(async move {
        let mut received = [false; QOS_MESSAGES];
        let mut delays = Vec::new();
        let mut file_len = 0;
        let mut control_received = bulk_bytes == 0;
        let mut bytes = [0; 1500];
        while delays.len() < QOS_MESSAGES || file_len < bulk_bytes || !control_received {
            let (count, peer) = remote.recv_from(&mut bytes).await?;
            anyhow::ensure!(peer == source, "unexpected loopback source");
            let now = Instant::now();
            match client.ingest(&bytes[..count], now)? {
                Received::Realtime(
                    channel @ (UdpChannel::Input | UdpChannel::CursorPos | UdpChannel::Microphone),
                    data,
                ) => {
                    let id = usize::from(data[0]);
                    anyhow::ensure!(
                        !received[id] && channel == qos_channel(id),
                        "wrong or duplicate realtime datagram"
                    );
                    let began = timestamps.lock().unwrap()[id].context("send time missing")?;
                    received[id] = true;
                    delays.push(began.elapsed());
                }
                Received::Reliable(ReliableStream::Control, messages) => {
                    if !messages.is_empty() {
                        assert_eq!(messages, [b"PTY control during bulk".to_vec()]);
                        control_received = true;
                    }
                    for ack in client.poll_reliable(ReliableStream::Control, now, 0)? {
                        remote.send_to(&ack, source).await?;
                    }
                }
                Received::Reliable(ReliableStream::Bulk, messages) => {
                    for message in messages {
                        anyhow::ensure!(
                            message.iter().all(|&byte| byte == 0xa5),
                            "corrupt bulk message"
                        );
                        file_len += message.len();
                    }
                    for ack in client.poll_reliable(ReliableStream::Bulk, now, 0)? {
                        remote.send_to(&ack, source).await?;
                    }
                }
                _ => {}
            }
        }
        delays.sort_unstable();
        Ok::<_, anyhow::Error>((delays[94], file_len))
    });
    if bulk_bytes > 0 {
        host.queue_reliable(ReliableStream::Bulk, &vec![0xa5; bulk_bytes]);
        host.queue_reliable(ReliableStream::Control, b"PTY control during bulk");
    }
    let mut clock = tokio::time::interval(QOS_PERIOD);
    let mut bulk_clock = tokio::time::interval(Duration::from_millis(1));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    bulk_clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut index = 0;
    let mut deferred = None::<strata_core::v5::session::RuntimeOutput>;
    let mut buffer = [0; 1500];
    let outcome = timeout(Duration::from_secs(25), async {
        loop {
            tokio::select! {
                biased;
                result = &mut reader => break result?,
                _ = clock.tick(), if index < QOS_MESSAGES => {
                    submitted.lock().unwrap()[index] = Some(Instant::now());
                    let bytes = host.send_realtime(qos_channel(index), &[index as u8])?;
                    tx.try_send(PacedPacket { class: PacketClass::Realtime, bytes })
                        .map_err(|_| anyhow::anyhow!("realtime queue overrun"))?;
                    index += 1;
                }
                result = ack_reader.recv_from(&mut buffer), if bulk_bytes > 0 => {
                    let (count, _) = result?;
                    host.ingest(&buffer[..count], Instant::now())?;
                }
                _ = bulk_clock.tick(), if bulk_bytes > 0 => {
                    if let Some(mut pending) = deferred.take() {
                        pending.dispatch(&tx);
                        if !pending.datagrams.is_empty() {
                            deferred = Some(pending);
                            continue;
                        }
                    }
                    let mut ready = host.poll_runtime(Instant::now(), 1180, MAX_BURST_BYTES)?;
                    ready.dispatch(&tx);
                    if !ready.datagrams.is_empty() { deferred = Some(ready); }
                }
            }
        }
    })
    .await;
    if outcome.is_err() {
        reader.abort();
    }
    outcome?
}

fn qos_channel(index: usize) -> UdpChannel {
    [
        UdpChannel::Input,
        UdpChannel::CursorPos,
        UdpChannel::Microphone,
    ][index % 3]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_f_stream_zero_p95_under_eight_mib_bulk() -> Result<()> {
    let (baseline, _) = measure_qos(0).await?;
    let (loaded, bytes) = measure_qos(8 * 1024 * 1024).await?;
    let increase = loaded.saturating_sub(baseline);
    eprintln!("F Stream 0 real UDP loopback p95 idle {baseline:?}, loaded {loaded:?}, increase {increase:?}; 100/100 datagrams, Stream 2 {bytes} bytes");
    assert_eq!(bytes, 8 * 1024 * 1024);
    assert!(
        increase < Duration::from_millis(2),
        "Stream 0 p95 exceeded budget: {increase:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_runtime_automatically_emits_measured_telemetry() -> Result<()> {
    use strata_core::v5::session::{
        LatestPreparedVideo, RuntimeBudget, RuntimeEvent, RuntimeIngress,
    };
    use tokio::sync::{mpsc, watch};

    let (mut host, mut client) = establish(StreamMode::Stream, Route::Lan)?;
    let (to_host, host_net) = mpsc::channel::<Vec<u8>>(128);
    let (to_client, client_net) = mpsc::channel::<Vec<u8>>(128);
    let host_pacer = Pacer::spawn(Route::Lan.mtu(), 20_000, 2000, move |packet| {
        to_client
            .try_send(packet.bytes.clone())
            .map_err(std::io::Error::other)
    })?;
    let client_pacer = Pacer::spawn(Route::Lan.mtu(), 20_000, 2000, move |packet| {
        to_host
            .try_send(packet.bytes.clone())
            .map_err(std::io::Error::other)
    })?;
    let (route, route_rx) = watch::channel(Route::Lan);
    let prepared = Arc::new(LatestPreparedVideo::default());
    let plan = host
        .video_preparation()
        .context("video preparation missing")?;
    let newest = test_frame(6, 24_000, KEYFRAME);
    prepared.replace(plan.prepare(&test_frame(5, 4000, KEYFRAME), None)?);
    prepared.replace(plan.prepare(&newest, None)?);

    let make_ingress = |network, video| {
        let (_, realtime) = mpsc::channel(4);
        let (_, control) = mpsc::channel(4);
        let (_, bulk) = mpsc::channel(4);
        RuntimeIngress {
            network,
            realtime,
            control,
            bulk,
            video,
            route: route_rx.clone(),
        }
    };
    let host_tx = host_pacer.sender();
    let client_tx = client_pacer.sender();
    let host_ingress = make_ingress(host_net, Some(prepared));
    let client_ingress = make_ingress(client_net, None);
    let (report, mut observed) = mpsc::channel(8);
    let budget = || RuntimeBudget {
        control_bytes: MAX_BURST_BYTES,
        bulk_bytes: MAX_BURST_BYTES,
        arq_interval: Duration::from_millis(2),
    };
    let send = tokio::spawn(async move {
        host.drive(host_ingress, &host_tx, budget(), |_| Ok(()))
            .await
    });
    let recv = tokio::spawn(async move {
        client
            .drive(client_ingress, &client_tx, budget(), |event| {
                report
                    .try_send(event)
                    .map_err(|_| anyhow::anyhow!("runtime event queue full"))
            })
            .await
    });
    timeout(Duration::from_secs(2), async {
        let mut saw_frame = false;
        while let Some(event) = observed.recv().await {
            match event {
                RuntimeEvent::Message(Received::Video(frame)) => {
                    assert_eq!(frame, newest);
                    saw_frame = true;
                }
                RuntimeEvent::Telemetry(report) if saw_frame => {
                    assert!(report.fps > 0.0 && report.bitrate_kbps > 0.0);
                    assert!(report.rtt_ms.is_some_and(|rtt| rtt > 0.0));
                    return Ok(());
                }
                _ => {}
            }
        }
        anyhow::bail!("media runtime ended before measured telemetry");
    })
    .await??;
    drop(route);
    send.await??;
    recv.await??;
    Ok(())
}

#[test]
fn route_classification_never_emits_5g_punch_and_maps_usb_lan_to_route_lan() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use strata_core::v5::nat::DirectKind;
    use strata_core::v5::relay::{classify_direct_path_kind, is_lan_socket_addr, is_mesh_socket_addr, is_usb_socket_addr};

    let usb_ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 20, 10, 2)), 47990);
    let lan_ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 25)), 47990);
    let mesh_ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)), 47990);
    let v6_ip = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2408, 0x8207, 0, 0, 0, 0, 0, 1)), 47990);
    let wan_ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8)), 51820);

    assert!(is_usb_socket_addr(usb_ip));
    assert!(is_lan_socket_addr(lan_ip));
    assert!(is_mesh_socket_addr(mesh_ip));
    assert_eq!(classify_direct_path_kind(DirectKind::Usb, usb_ip), "usb");
    assert_eq!(classify_direct_path_kind(DirectKind::Reflexive, usb_ip), "usb");
    assert_eq!(classify_direct_path_kind(DirectKind::Reflexive, lan_ip), "lan");
    assert_eq!(classify_direct_path_kind(DirectKind::Reflexive, mesh_ip), "mesh");
    assert_eq!(classify_direct_path_kind(DirectKind::Reflexive, v6_ip), "ipv6_direct");
    assert_eq!(classify_direct_path_kind(DirectKind::Birthday, wan_ip), "p2p");
    assert_eq!(classify_direct_path_kind(DirectKind::Upnp, wan_ip), "p2p");
    assert_eq!(classify_direct_path_kind(DirectKind::Reflexive, wan_ip), "p2p");
}

#[test]
fn pacer_sustains_ten_and_thirty_mbps_and_never_truncates_keyframes() -> Result<()> {
    use std::collections::BTreeMap;
    use std::sync::mpsc;
    use strata_core::v5::pacer::{PacedPacket, Pacer, PacketClass, MAX_BURST_BYTES};

    fn measure_raw_pacer_mbps(rate_kbps: u32, frame_bytes: usize, frame_count: usize) -> Result<(f64, usize)> {
        let mtu = 1180;
        let pkts_per_frame = frame_bytes.div_ceil(mtu);
        let total_expected_pkts = pkts_per_frame * frame_count;
        let (tx_out, rx_out) = mpsc::channel::<(Instant, usize)>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let pacer = Pacer::spawn(mtu, rate_kbps, 0, move |packet| {
            if packet.class == PacketClass::Video {
                if packet.bytes[0] == 1 {
                    let _ = started_tx.send(());
                }
                let _ = tx_out.send((Instant::now(), packet.bytes.len()));
            }
            Ok(())
        })?;
        let sender = pacer.sender();
        for _ in 0..frame_count {
            let mut pkts = Vec::with_capacity(pkts_per_frame);
            for i in 0..pkts_per_frame {
                let mut pkt = vec![0u8; mtu];
                pkt[0] = u8::from(i == 0);
                pkts.push(pkt);
            }
            sender.publish_video_frame(pkts, false)?;
            // Wait until pacer consumes this frame from the wait slot so zero idle gaps
            // and zero wait-slot overwrites occur.
            started_rx.recv_timeout(Duration::from_secs(2))?;
        }
        let mut captures = Vec::with_capacity(total_expected_pkts);
        let deadline = Instant::now() + Duration::from_secs(5);
        while captures.len() < total_expected_pkts && Instant::now() < deadline {
            match rx_out.recv_timeout(Duration::from_millis(250)) {
                Ok(item) => captures.push(item),
                Err(_) => break,
            }
        }
        assert_eq!(
            captures.len(),
            total_expected_pkts,
            "missing raw pacer packets: got {}/{total_expected_pkts}",
            captures.len()
        );
        let first_t = captures.first().unwrap().0;
        let last_t = captures.last().unwrap().0;
        let elapsed_s = (last_t - first_t).as_secs_f64().max(0.001);
        let total_bytes: usize = captures.iter().skip(1).map(|(_, l)| *l).sum();
        let mbps = (total_bytes as f64 * 8.0) / elapsed_s / 1_000_000.0;
        let mut max_1ms = 0usize;
        for (at, _) in &captures {
            let b: usize = captures
                .iter()
                .filter(|(other, _)| {
                    *other >= *at && other.saturating_duration_since(*at) < Duration::from_millis(1)
                })
                .map(|(_, l)| *l)
                .sum();
            max_1ms = max_1ms.max(b);
        }
        Ok((mbps, max_1ms))
    }

    // 1) 60fps 120KB keyframe + 25KB P-frame stream on 10 Mbps Pacer:
    //    - 0 keyframe truncations (100% of started keyframes deliver every fragment)
    //    - average sustained throughput >= 8.5 Mbps
    //    - max 1ms sliding burst <= 10,000 B
    let mtu = 1180;
    let kf_pkts = 120_000usize.div_ceil(mtu); // 102 packets
    let pf_pkts = 25_000usize.div_ceil(mtu);  // 22 packets
    let (ev_tx, ev_rx) = mpsc::channel::<(Instant, u32, u8, u16, u16, usize)>();
    let pacer = Pacer::spawn(mtu, 10_000, 0, move |pkt| {
        if pkt.class == PacketClass::Video && pkt.bytes.len() >= 9 {
            let fid = u32::from_le_bytes(pkt.bytes[0..4].try_into().unwrap());
            let is_kf = pkt.bytes[4];
            let idx = u16::from_le_bytes(pkt.bytes[5..7].try_into().unwrap());
            let total = u16::from_le_bytes(pkt.bytes[7..9].try_into().unwrap());
            let _ = ev_tx.send((Instant::now(), fid, is_kf, idx, total, pkt.bytes.len()));
        }
        Ok(())
    })?;
    let tx = pacer.sender();
    let total_frames = 75u32; // ~1.25s at 60fps
    for fid in 0..total_frames {
        let is_kf = fid % 30 == 0;
        let n = if is_kf { kf_pkts } else { pf_pkts };
        let mut packets = Vec::with_capacity(n);
        for idx in 0..n {
            let mut buf = vec![0x5Au8; mtu];
            buf[0..4].copy_from_slice(&fid.to_le_bytes());
            buf[4] = u8::from(is_kf);
            buf[5..7].copy_from_slice(&(idx as u16).to_le_bytes());
            buf[7..9].copy_from_slice(&(n as u16).to_le_bytes());
            packets.push(buf);
        }
        tx.publish_video_frame(packets, is_kf)?;
        std::thread::sleep(Duration::from_micros(16_667));
    }
    let mut captured = Vec::new();
    let wait_end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < wait_end {
        match ev_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(item) => captured.push(item),
            Err(_) => break,
        }
    }
    drop(pacer);

    let mut per_frame: BTreeMap<u32, (u8, u16, Vec<u16>)> = BTreeMap::new();
    for &(_, fid, is_kf, idx, total, _) in &captured {
        let entry = per_frame.entry(fid).or_insert((is_kf, total, Vec::new()));
        entry.2.push(idx);
    }
    let keyframes_started: Vec<_> = per_frame.iter().filter(|(_, (kf, _, _))| *kf == 1).collect();
    assert!(!keyframes_started.is_empty(), "expected at least 1 keyframe emitted");
    for (fid, (_, total, indices)) in &keyframes_started {
        let expected: Vec<u16> = (0..*total).collect();
        assert_eq!(
            indices, &expected,
            "keyframe {fid} was truncated: got {}/{} fragments",
            indices.len(),
            total
        );
    }
    let first_at = captured.first().unwrap().0;
    let last_at = captured.last().unwrap().0;
    let window_secs = (last_at - first_at).as_secs_f64();
    let total_vid_bytes: usize = captured.iter().skip(1).map(|c| c.5).sum();
    let sustained_mbps = (total_vid_bytes as f64 * 8.0) / window_secs / 1_000_000.0;
    let mut max_burst_1ms = 0usize;
    for &(at, _, _, _, _, _) in &captured {
        let sum: usize = captured
            .iter()
            .filter(|(t, _, _, _, _, _)| {
                *t >= at && t.saturating_duration_since(at) < Duration::from_millis(1)
            })
            .map(|c| c.5)
            .sum();
        max_burst_1ms = max_burst_1ms.max(sum);
    }
    eprintln!(
        "v5.0.3 Pacer 60fps 120KB-I+25KB-P @10Mbps: keyframes_complete={}, avg={:.2} Mbps, max_1ms_burst={} B",
        keyframes_started.len(),
        sustained_mbps,
        max_burst_1ms
    );
    assert!(
        sustained_mbps >= 8.5,
        "10 Mbps Pacer 60fps video throughput {sustained_mbps:.2} Mbps < 8.5 Mbps"
    );
    assert!(
        max_burst_1ms <= MAX_BURST_BYTES,
        "1ms burst {max_burst_1ms} exceeded {MAX_BURST_BYTES}"
    );

    // 2) Raw sustained Pacer throughput at 10 Mbps (>= 9.2 Mbps) and 30 Mbps (>= 27.0 Mbps)
    let (mbps10, burst10) = measure_raw_pacer_mbps(10_000, 120_000, 5)?;
    let (mbps30, burst30) = measure_raw_pacer_mbps(30_000, 180_000, 8)?;
    eprintln!(
        "v5.0.3 Raw Pacer throughput: 10M={mbps10:.2} Mbps (1ms_burst={burst10}B), 30M={mbps30:.2} Mbps (1ms_burst={burst30}B)"
    );
    assert!(mbps10 >= 9.2, "raw 10 Mbps Pacer measured {mbps10:.2} Mbps < 9.2 Mbps");
    assert!(mbps30 >= 27.0, "raw 30 Mbps Pacer measured {mbps30:.2} Mbps < 27.0 Mbps");
    assert!(burst10 <= MAX_BURST_BYTES && burst30 <= MAX_BURST_BYTES);

    // 3) Waiting slot keyframe must NOT be overwritten by a trailing P-frame
    let (hold_tx, hold_rx) = mpsc::sync_channel::<()>(1);
    let (waiting_tx, waiting_rx) = mpsc::sync_channel::<()>(1);
    let (res_tx, res_rx) = mpsc::channel::<u8>();
    let hold_rx = std::sync::Mutex::new(Some(hold_rx));
    let pacer3 = Pacer::spawn(1180, 20_000, 0, move |pkt| {
        if pkt.class == PacketClass::Realtime {
            if let Some(rx) = hold_rx.lock().unwrap().take() {
                let _ = waiting_tx.send(());
                let _ = rx.recv();
            }
        } else if pkt.class == PacketClass::Video {
            let _ = res_tx.send(pkt.bytes[0]);
        }
        Ok(())
    })?;
    let tx3 = pacer3.sender();
    tx3.try_send(PacedPacket {
        class: PacketClass::Realtime,
        bytes: vec![9],
    })
    .unwrap();
    waiting_rx.recv_timeout(Duration::from_secs(1))?;
    tx3.publish_video_frame(vec![vec![1; 1000]; 10], true)?;
    tx3.publish_video_frame(vec![vec![2; 1000]; 10], false)?;
    hold_tx.send(())?;
    for _ in 0..10 {
        let marker = res_rx.recv_timeout(Duration::from_secs(1))?;
        assert_eq!(marker, 1, "trailing P-frame overwrote waiting keyframe");
    }
    Ok(())
}
