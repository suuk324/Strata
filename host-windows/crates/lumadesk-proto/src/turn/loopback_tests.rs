use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::assist::{AssistEvent, AssistHost, Datagram};
use crate::client::session::{
    CloseOutcome, ConnectionIdentity, Credential, StreamClient, StreamEvent,
};
use crate::client::turn_relay::TurnRelay;
#[cfg(feature = "controller-wan")]
use crate::client::turn_socket::TurnSocket;
use crate::crypto::HostIdentity;

const USER: &str = "local-test";
const PASSWORD: &str = "local-test-only";
const REALM: &str = "strata-loopback";

fn bound() -> Result<UdpSocket> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_read_timeout(Some(Duration::from_millis(5)))?;
    Ok(socket)
}

fn error_response(kind: u16, id: &[u8; 12], code: u16, nonce: &str) -> Vec<u8> {
    let mut attrs = Vec::new();
    let code = [0, 0, (code / 100) as u8, (code % 100) as u8];
    push_attr(&mut attrs, ATTR_ERROR_CODE, &code);
    push_attr(&mut attrs, ATTR_REALM, REALM.as_bytes());
    push_attr(&mut attrs, ATTR_NONCE, nonce.as_bytes());
    finalize_stun_turn_packet(kind, id, &attrs, None)
}

fn send_all(socket: &UdpSocket, packets: Vec<Datagram>) -> Result<()> {
    for (peer, packet) in packets {
        socket.send_to(&packet, peer)?;
    }
    Ok(())
}

#[test]
fn authenticated_turn_route_carries_pairing_video_refresh_and_close() -> Result<()> {
    exercise(TurnPath::Udp)
}

#[cfg(feature = "controller-wan")]
#[test]
fn tcp_turn_carries_pairing_video_refresh_and_close() -> Result<()> {
    exercise(TurnPath::Tcp)
}

#[cfg(feature = "controller-wan")]
#[test]
fn tls_turn_verifies_server_and_carries_pairing_video_refresh_and_close() -> Result<()> {
    exercise(TurnPath::Tls)
}

#[derive(Clone, Copy, PartialEq)]
enum TurnPath {
    Udp,
    #[cfg(feature = "controller-wan")]
    Tcp,
    #[cfg(feature = "controller-wan")]
    Tls,
}

fn exercise(path: TurnPath) -> Result<()> {
    let owner_udp = bound()?;
    let owner_addr = owner_udp.local_addr()?;
    let identity = HostIdentity::generate();
    let identity_key = identity.public_bytes();
    let mut owner = AssistHost::new(
        identity,
        "TURN loopback owner".into(),
        false,
        Instant::now(),
    );
    owner.set_video_size(640, 360)?;
    let fingerprint = owner.fingerprint();
    let pin = owner.pin().to_owned();
    let owner_task = thread::spawn(move || -> Result<()> {
        let frame = [0x29; 2500];
        let mut buffer = [0; 4096];
        let limit = Instant::now() + Duration::from_secs(10);
        while Instant::now() < limit {
            match owner_udp.recv_from(&mut buffer) {
                Ok((length, peer)) => {
                    let (packets, events) =
                        owner.receive(peer, &buffer[..length], Instant::now())?;
                    send_all(&owner_udp, packets)?;
                    for event in events {
                        match event {
                            AssistEvent::Request { session_id, .. } => {
                                let response =
                                    owner.approve(session_id, false, Instant::now())?.unwrap();
                                send_all(&owner_udp, response)?;
                            }
                            AssistEvent::Keyframe => {
                                send_all(&owner_udp, owner.video(1, 1, true, &frame)?)?
                            }
                            AssistEvent::Ended => return Ok(()),
                            _ => {}
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => return Err(error.into()),
            }
            send_all(&owner_udp, owner.tick(Instant::now())?.0)?;
        }
        anyhow::bail!("isolated owner never saw a confirmed close");
    });

    let server = bound()?;
    let server_addr = server.local_addr()?;
    let relay = bound()?;
    relay.connect(owner_addr)?;
    let published = relay.local_addr()?;
    let renewed = Arc::new(AtomicBool::new(false));
    let observed_renewal = renewed.clone();
    let relay_task = thread::spawn(move || -> Result<()> {
        let key = compute_turn_ha1(USER, REALM, PASSWORD);
        let mut nonce = "nonce-one";
        let mut viewer_bound = None;
        let mut saw_challenge = false;
        let mut saw_allocation = false;
        let mut buffer = [0; 4096];
        let mut relayed_data = [0; 4096];
        let limit = Instant::now() + Duration::from_secs(10);
        while Instant::now() < limit {
            match server.recv_from(&mut buffer) {
                Ok((length, from)) => {
                    let request = &buffer[..length];
                    if let Some((channel, payload)) = parse_channel_data(request) {
                        assert_eq!((channel, viewer_bound), (0x4000, Some(from)));
                        relay.send(payload)?;
                    } else {
                        assert_eq!(&request[4..8], &STUN_MAGIC_BYTES);
                        let id: [u8; 12] = request[8..20].try_into()?;
                        let kind = u16::from_be_bytes(request[0..2].try_into()?);
                        let auth = TurnAuthContext {
                            username: USER,
                            realm: REALM,
                            nonce,
                            ha1_key: &key,
                        };
                        let response = match kind {
                            MSG_ALLOCATE_REQ
                                if request == build_allocate_request(&id, 600, None) =>
                            {
                                if path == TurnPath::Udp && !saw_challenge {
                                    saw_challenge = true;
                                    continue; // UDP transaction retransmits after one lost response.
                                }
                                error_response(MSG_ALLOCATE_ERR, &id, 401, nonce)
                            }
                            MSG_ALLOCATE_REQ => {
                                assert_eq!(request, build_allocate_request(&id, 600, Some(&auth)));
                                saw_allocation = true;
                                let mut attrs = Vec::new();
                                push_attr(
                                    &mut attrs,
                                    ATTR_XOR_RELAYED_ADDRESS,
                                    &encode_xor_addr(published, &id),
                                );
                                push_attr(&mut attrs, ATTR_LIFETIME, &1u32.to_be_bytes());
                                let mut altered = finalize_stun_turn_packet(
                                    MSG_ALLOCATE_OK,
                                    &id,
                                    &attrs,
                                    Some(&auth),
                                );
                                *altered.last_mut().unwrap() ^= 1;
                                server.send_to(&altered, from)?;
                                finalize_stun_turn_packet(MSG_ALLOCATE_OK, &id, &attrs, Some(&auth))
                            }
                            MSG_CHANNEL_BIND_REQ => {
                                assert!(saw_allocation);
                                assert_eq!(
                                    request,
                                    build_channel_bind_request(&id, 0x4000, owner_addr, &auth)
                                );
                                viewer_bound = Some(from);
                                finalize_stun_turn_packet(
                                    MSG_CHANNEL_BIND_OK,
                                    &id,
                                    &[],
                                    Some(&auth),
                                )
                            }
                            MSG_REFRESH_REQ if request == build_refresh_request(&id, 0, &auth) => {
                                assert!(observed_renewal.load(Ordering::Acquire));
                                return Ok(());
                            }
                            MSG_REFRESH_REQ => {
                                assert_eq!(request, build_refresh_request(&id, 600, &auth));
                                if nonce == "nonce-one" {
                                    nonce = "nonce-two";
                                    error_response(MSG_REFRESH_ERR, &id, 438, nonce)
                                } else {
                                    observed_renewal.store(true, Ordering::Release);
                                    let mut attrs = Vec::new();
                                    push_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                                    finalize_stun_turn_packet(
                                        MSG_REFRESH_OK,
                                        &id,
                                        &attrs,
                                        Some(&auth),
                                    )
                                }
                            }
                            _ => anyhow::bail!("unexpected TURN request {kind:#x}"),
                        };
                        server.send_to(&response, from)?;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => return Err(error.into()),
            }
            if let (Some(viewer), Some(length)) =
                (viewer_bound, read_udp(&relay, &mut relayed_data)?)
            {
                server.send_to(&wrap_channel_data(0x4000, &relayed_data[..length]), viewer)?;
            }
        }
        anyhow::bail!("isolated TURN allocation was not released");
    });

    #[cfg(feature = "controller-wan")]
    let mut stream_task = None;
    let route = match path {
        TurnPath::Udp => TurnRelay::open(server_addr, owner_addr, USER, PASSWORD, || false)?,
        #[cfg(feature = "controller-wan")]
        TurnPath::Tcp | TurnPath::Tls => {
            use std::net::TcpListener;

            let listener = TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            stream_task = Some(thread::spawn(move || {
                bridge_stream(listener, server_addr, path)
            }));
            let socket = if path == TurnPath::Tls {
                TurnSocket::tls_with_roots(address, "localhost", test_roots()?, &|| false)?
            } else {
                TurnSocket::tcp(address, &|| false)?
            };
            TurnRelay::open_on(socket, owner_addr, USER, PASSWORD, || false)?
        }
    };
    assert_eq!(route.relayed_addr(), published);
    let mut client = StreamClient::connect_relayed(
        route,
        ConnectionIdentity {
            client_id: "loopback-turn",
            client_name: "TURN loopback viewer",
            platform: "windows",
            host_fingerprint: &fingerprint,
            pinned_host_identity: Some(identity_key),
        },
        Credential::Pin(&pin),
        || false,
        |_| {},
    )?;
    client.start(640, 360, 30)?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut first_frame = false;
    while Instant::now() < deadline {
        for event in client.poll()? {
            if let StreamEvent::Frame(frame) = event {
                assert_eq!(frame.data, vec![0x29; 2500]);
                first_frame = true;
            }
        }
        if first_frame && renewed.load(Ordering::Acquire) {
            assert_eq!(client.close()?, CloseOutcome::Confirmed);
            owner_task.join().expect("owner thread panicked")?;
            #[cfg(feature = "controller-wan")]
            if let Some(task) = stream_task {
                task.join().expect("stream fixture panicked")?;
            }
            return relay_task.join().expect("relay thread panicked");
        }
    }
    anyhow::bail!("relay did not forward media and renew in time");
}

#[cfg(feature = "controller-wan")]
fn test_roots() -> Result<rustls::RootCertStore> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut roots = rustls::RootCertStore::empty();
    roots.add(
        STANDARD
            .decode(include_str!("fixtures/root.der.b64").trim())?
            .into(),
    )?;
    Ok(roots)
}

#[cfg(feature = "controller-wan")]
fn test_server() -> Result<rustls::ServerConnection> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    // This self-contained key and CA are exclusively for the local fixture.
    let certificate = STANDARD.decode(include_str!("fixtures/leaf.der.b64").trim())?;
    let key = PrivatePkcs8KeyDer::from(
        STANDARD.decode(include_str!("fixtures/leaf-pkcs8.der.b64").trim())?,
    );
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.into()], key.into())?;
    Ok(rustls::ServerConnection::new(Arc::new(config))?)
}

#[cfg(feature = "controller-wan")]
#[test]
fn tls_turn_rejects_the_wrong_server_name() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = thread::spawn(move || -> Result<()> {
        let (mut tcp, _) = listener.accept()?;
        tcp.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut tls = test_server()?;
        let mut application = [0; 20];
        use std::io::Read;
        let mut stream = rustls::Stream::new(&mut tls, &mut tcp);
        assert!(
            stream.read_exact(&mut application).is_err(),
            "unverified TLS carried TURN data"
        );
        Ok(())
    });
    let rejected = TurnSocket::tls_with_roots(address, "wrong.invalid", test_roots()?, &|| false);
    assert!(rejected.err().unwrap().to_string().contains("证书验证失败"));
    server.join().expect("TLS fixture panicked")
}

#[cfg(feature = "controller-wan")]
fn bridge_stream(
    listener: std::net::TcpListener,
    server: SocketAddr,
    path: TurnPath,
) -> Result<()> {
    let (tcp, _) = listener.accept()?;
    tcp.set_read_timeout(Some(Duration::from_millis(15)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(1)))?;
    tcp.set_nodelay(true)?;
    let upstream = bound()?;
    upstream.connect(server)?;
    if path == TurnPath::Tls {
        pump(rustls::StreamOwned::new(test_server()?, tcp), upstream)
    } else {
        pump(tcp, upstream)
    }
}

#[cfg(feature = "controller-wan")]
fn pump(mut stream: impl std::io::Read + std::io::Write, upstream: UdpSocket) -> Result<()> {
    let mut incoming = [0; 127];
    let mut relay = [0; 4096];
    let mut pending = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match stream.read(&mut incoming) {
            Ok(0) => anyhow::bail!("fixture stream closed before TURN release"),
            Ok(length) => pending.extend_from_slice(&incoming[..length]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error.into()),
        }
        while let Some((request, consumed)) = extract_turn_tcp_frame(&pending) {
            pending.drain(..consumed);
            upstream.send(&request)?;
            if request.starts_with(&MSG_REFRESH_REQ.to_be_bytes())
                && request.get(20..28) == Some(&[0, 0x0d, 0, 4, 0, 0, 0, 0])
            {
                return Ok(());
            }
        }
        if let Some(length) = read_udp(&upstream, &mut relay)? {
            let response = encode_turn_tcp_frame(&relay[..length]);
            // Split the header across actual writes before sending the remainder.
            stream.write_all(&response[..3])?;
            stream.flush()?;
            stream.write_all(&response[3..])?;
            stream.flush()?;
        }
    }
    anyhow::bail!("fixture stream never received TURN release")
}

fn read_udp(socket: &UdpSocket, buffer: &mut [u8]) -> Result<Option<usize>> {
    match socket.recv(buffer) {
        Ok(length) => Ok(Some(length)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
