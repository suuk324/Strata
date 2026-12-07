use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;

use super::*;
use crate::arq::{ArqPacket, ArqStreamEngine, STREAM_CONTROL};
use crate::control::{
    decode_control_payload, encode_control_payload, AuthRequest, AuthResponse, ClientHello,
    ControlMsgType, HostCapabilities, PingPong, ServerHello, StreamStartedResponse,
};
use crate::crypto::{EphemeralKeyPair, HostIdentity, SessionCipher, DIRECTION_C2S, DIRECTION_S2C};
use crate::media::{
    build_plain_udp_packet, open_udp_packet, packetize_video_frame, seal_udp_packet, UdpChannel,
    UdpEnvelopeHeader, VideoCodecId, SESSION_CLOSE_CONFIRMED, SESSION_CLOSE_REQUEST,
    UDP_HEADER_LEN,
};
use crate::PROTOCOL_VERSION;

const TOKEN: &str = "isolated-remembered-device";

#[derive(Clone, Copy)]
enum HostBehavior {
    Current(Option<Interruption>),
    Legacy { yuv444: bool },
}

struct Session<'a> {
    socket: &'a UdpSocket,
    peer: SocketAddr,
    id: u32,
    cipher: SessionCipher,
    arq: ArqStreamEngine,
    outgoing: HashMap<u8, u64>,
}

impl Session<'_> {
    fn send(&mut self, channel: UdpChannel, payload: &[u8]) -> Result<()> {
        let seq = self.outgoing.entry(channel as u8).or_insert(1);
        let packet = seal_udp_packet(&self.cipher, DIRECTION_S2C, self.id, channel, *seq, payload)?;
        *seq += 1;
        self.socket.send_to(&packet, self.peer)?;
        Ok(())
    }

    fn queue(&mut self, kind: ControlMsgType, payload: &impl Serialize) -> Result<()> {
        self.arq
            .queue_message(&encode_control_payload(kind, payload)?);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        for packet in self.arq.poll_transmit(Instant::now()) {
            self.send(UdpChannel::ReliableControl, &packet.encode())?;
        }
        Ok(())
    }
}

fn serve(
    socket: &UdpSocket,
    key: &HostIdentity,
    id: u32,
    behavior: HostBehavior,
) -> Result<SocketAddr> {
    let first_failure = match behavior {
        HostBehavior::Current(interruption) => interruption,
        HostBehavior::Legacy { .. } => None,
    };
    let mut buffer = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(15);
    let (peer, hello) = loop {
        ensure!(
            Instant::now() < deadline,
            "viewer never sent a new handshake"
        );
        let Some((n, from)) = receive(socket, &mut buffer)? else {
            continue;
        };
        let Ok(header) = UdpEnvelopeHeader::from_bytes(&buffer[..n]) else {
            continue;
        };
        if header.channel == UdpChannel::HandshakePlain {
            let (kind, raw) = decode_control_payload(&buffer[UDP_HEADER_LEN..n])?;
            if kind == ControlMsgType::ClientHello {
                break (from, serde_json::from_slice::<ClientHello>(raw)?);
            }
        }
    };
    let private = EphemeralKeyPair::generate();
    let client_ephemeral: [u8; 32] = STANDARD
        .decode(&hello.ephemeral_pubkey_b64)?
        .try_into()
        .unwrap();
    let salt = [id as u8; 16];
    let host = ServerHello {
        protocol_version: PROTOCOL_VERSION,
        min_supported_version: PROTOCOL_VERSION,
        compatible: true,
        incompatible_reason: None,
        host_id: key.fingerprint(),
        device_code: String::new(),
        host_name: "isolated recovery host".into(),
        session_id: id,
        ephemeral_pubkey_b64: STANDARD.encode(private.public),
        salt_b64: STANDARD.encode(salt),
        identity_pubkey_b64: STANDARD.encode(key.public_bytes()),
        handshake_sig_b64: STANDARD.encode(key.sign_handshake(
            &client_ephemeral,
            &private.public,
            &salt,
        )),
        pairing_required: true,
        capabilities: HostCapabilities {
            codecs: vec!["h264".into()],
            audio_codecs: Vec::new(),
            max_fps: 30,
            gpu_name: String::new(),
            supports_nvenc_zero_copy: false,
            supports_hdr10: false,
            supports_yuv444: false,
            supports_hardware_cursor: false,
            supports_window_capture: false,
            virtual_mic_ready: false,
            virtual_mic_name: None,
        },
    };
    let bytes = encode_control_payload(ControlMsgType::ServerHello, &host)?;
    let offer = build_plain_udp_packet(
        id,
        UdpChannel::HandshakePlain,
        u64::from(hello.nonce_id),
        &bytes,
    );
    socket.send_to(&offer, peer)?;
    let cipher = SessionCipher::new(&private.derive_session_key(&client_ephemeral, &salt)?);
    let mut session = Session {
        socket,
        peer,
        id,
        cipher,
        arq: ArqStreamEngine::new(STREAM_CONTROL),
        outgoing: HashMap::new(),
    };
    let mut authenticated = false;
    while Instant::now() < deadline {
        session.flush()?;
        let Some((n, from)) = receive(socket, &mut buffer)? else {
            continue;
        };
        if from != peer {
            continue;
        }
        let Ok((header, payload)) = open_udp_packet(&session.cipher, DIRECTION_C2S, &buffer[..n])
        else {
            continue;
        };
        if header.session_id != id {
            continue;
        }
        match header.channel {
            UdpChannel::SessionClose if payload == SESSION_CLOSE_REQUEST => {
                ensure!(
                    matches!(behavior, HostBehavior::Current(_)),
                    "legacy host got a new close request"
                );
                session.send(UdpChannel::SessionClose, &SESSION_CLOSE_CONFIRMED)?;
                return Ok(peer);
            }
            UdpChannel::Input if id == 2 => {
                bail!("a pointer from the previous connection reached the new session")
            }
            UdpChannel::ReliableControl => {
                for message in session.arq.on_receive(ArqPacket::decode(&payload)?) {
                    let (kind, raw) = decode_control_payload(&message)?;
                    match kind {
                        ControlMsgType::AuthRequest => {
                            let auth: AuthRequest = serde_json::from_slice(raw)?;
                            if id == 1 {
                                assert_eq!(auth.pin.as_deref(), Some("246810"));
                            } else {
                                assert!(auth.pin.is_none());
                                assert_eq!(auth.auth_token.as_deref(), Some(TOKEN));
                            }
                            authenticated = true;
                            let response = AuthResponse {
                                ok: true,
                                auth_token: Some(TOKEN.into()),
                                session_id: id,
                                displays: Vec::new(),
                                error_code: None,
                                retry_after_s: None,
                                error: None,
                                session_close_confirmation: true,
                                mic_uplink_status: false,
                                terminal_status: false,
                            };
                            if matches!(behavior, HostBehavior::Legacy { .. }) {
                                // v3.0.0 did not serialize capability fields in AuthResponse.
                                session.queue(ControlMsgType::AuthResponse, &serde_json::json!({
                                    "ok": response.ok, "auth_token": response.auth_token,
                                    "session_id": response.session_id, "displays": response.displays,
                                    "error_code": null, "retry_after_s": null, "error": null,
                                }))?;
                            } else {
                                session.queue(ControlMsgType::AuthResponse, &response)?;
                            }
                        }
                        ControlMsgType::Ping if authenticated => {
                            session.queue(
                                ControlMsgType::Pong,
                                &serde_json::from_slice::<PingPong>(raw)?,
                            )?;
                        }
                        ControlMsgType::StartStream
                            if authenticated && first_failure != Some(Interruption::Startup) =>
                        {
                            let request: crate::control::StartStreamRequest =
                                serde_json::from_slice(raw)?;
                            assert!(request.sdr_420_only);
                            let format = StreamStartedResponse {
                                width: 640,
                                height: 360,
                                fps: 30,
                                codec: "h264".into(),
                                audio_codec: "none".into(),
                                sample_rate: 0,
                                channels: 0,
                                encoder_name: "fixture".into(),
                                full_range: false,
                                hdr10: false,
                                yuv444: matches!(behavior, HostBehavior::Legacy { yuv444: true }),
                                native_width: 640,
                                native_height: 360,
                                first_video_frame_id: None,
                                desktop_hdr_enabled: None,
                                capture_hwnd: None,
                            };
                            session.queue(ControlMsgType::StreamStarted, &format)?;
                            session.flush()?;
                            if format.yuv444 {
                                continue;
                            }
                            for shard in packetize_video_frame(
                                1,
                                0,
                                VideoCodecId::H264,
                                true,
                                0,
                                &[id as u8; 1400],
                                true,
                                0.0,
                            )? {
                                session.send(UdpChannel::Video, &shard.encode())?;
                            }
                            if first_failure == Some(Interruption::Link) {
                                return Ok(peer);
                            }
                        }
                        ControlMsgType::ReliableInput if id == 2 => {
                            bail!("a key from the previous connection reached the new session")
                        }
                        ControlMsgType::Disconnect
                            if authenticated && matches!(behavior, HostBehavior::Legacy { .. }) =>
                        {
                            return Ok(peer);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    bail!("viewer did not close the isolated session")
}

fn receive(socket: &UdpSocket, buffer: &mut [u8]) -> Result<Option<(usize, SocketAddr)>> {
    match socket.recv_from(buffer) {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn exercise(first_failure: Interruption) -> Result<()> {
    let host = UdpSocket::bind("127.0.0.1:0")?;
    host.set_read_timeout(Some(Duration::from_millis(8)))?;
    let endpoint = host.local_addr()?;
    let key = HostIdentity::generate();
    let public = key.public_bytes();
    let fingerprint = key.fingerprint();
    let server = thread::spawn(move || -> Result<()> {
        serve(&host, &key, 1, HostBehavior::Current(Some(first_failure)))?;
        serve(&host, &key, 2, HostBehavior::Current(None))?;
        Ok(())
    });
    let identity = ConnectionIdentity {
        client_id: "viewer",
        client_name: "isolated",
        platform: "windows",
        host_fingerprint: &fingerprint,
        pinned_host_identity: Some(public),
    };
    let mut original =
        StreamClient::connect(endpoint, identity, Credential::Pin("246810"), || false)?;
    original.start(640, 360, 30)?;
    let mut interrupted_at = Instant::now();
    let mut viewer = RecoverableStream::new(
        original,
        &endpoint.to_string(),
        identity,
        None,
        None,
        (640, 360, 30),
    );
    let deadline = Instant::now() + Duration::from_secs(13);
    let mut recovered = false;
    let mut retry_started = None;
    let mut first_frame = false;
    while Instant::now() < deadline {
        for event in viewer.poll()? {
            match event {
                StreamEvent::Recovering(_) => {
                    assert_eq!(viewer.interrupted, Some(first_failure));
                    assert_eq!(first_frame, first_failure == Interruption::Link);
                    retry_started = Some(Instant::now());
                    viewer.move_pointer(100, 200)?;
                    viewer.send_input(&[InputEvent::MouseButton {
                        button: 1,
                        down: true,
                    }])?;
                    viewer.recover(|| false, |_| {})?;
                    assert!(viewer.remembered.is_none());
                    recovered = true;
                }
                StreamEvent::Frame(frame) if recovered => {
                    assert_eq!(frame.data, vec![2; 1400]);
                    println!(
                        "{first_failure:?}: interruption-to-new-frame {:.1} ms, retry-to-new-frame {:.1} ms",
                        interrupted_at.elapsed().as_secs_f64() * 1000.0,
                        retry_started.unwrap().elapsed().as_secs_f64() * 1000.0,
                    );
                    assert_eq!(viewer.close()?, CloseOutcome::Confirmed);
                    return server.join().expect("recovery fixture panicked");
                }
                StreamEvent::Frame(frame) => {
                    assert_eq!(frame.data, vec![1; 1400]);
                    first_frame = true;
                    interrupted_at = Instant::now();
                }
                _ => {}
            }
        }
    }
    bail!("viewer did not recover the new stream")
}

#[test]
fn lost_link_reauthenticates_and_receives_a_fresh_frame() -> Result<()> {
    exercise(Interruption::Link)
}

#[test]
fn no_first_frame_closes_old_session_before_reauthenticating() -> Result<()> {
    exercise(Interruption::Startup)
}

#[test]
fn legacy_auth_and_disconnect_work_and_unsupported_color_has_a_specific_error() -> Result<()> {
    let host = UdpSocket::bind("127.0.0.1:0")?;
    host.set_read_timeout(Some(Duration::from_millis(8)))?;
    let endpoint = host.local_addr()?;
    let key = HostIdentity::generate();
    let public = key.public_bytes();
    let fingerprint = key.fingerprint();
    // A host stays bound while it waits for further pairings after a session ends.
    let socket = host.try_clone()?;
    let server = thread::spawn(move || -> Result<()> {
        serve(&socket, &key, 1, HostBehavior::Legacy { yuv444: false })?;
        serve(&socket, &key, 2, HostBehavior::Legacy { yuv444: true })?;
        Ok(())
    });
    let identity = ConnectionIdentity {
        client_id: "viewer",
        client_name: "isolated",
        platform: "windows",
        host_fingerprint: &fingerprint,
        pinned_host_identity: Some(public),
    };
    let mut client =
        StreamClient::connect(endpoint, identity, Credential::Pin("246810"), || false)?;
    let remembered = client.pairing_token().expect("legacy token").to_owned();
    client.start(640, 360, 30)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let first_frame = loop {
        ensure!(Instant::now() < deadline, "legacy SDR stream did not start");
        if let Some(frame) = client.poll()?.into_iter().find_map(|event| match event {
            StreamEvent::Frame(frame) => Some(frame),
            _ => None,
        }) {
            break frame;
        }
    };
    assert_eq!(first_frame.data, vec![1; 1400]);
    assert_eq!(client.close()?, CloseOutcome::Unconfirmed);

    let mut client =
        StreamClient::connect(endpoint, identity, Credential::Token(&remembered), || false)?;
    client.start(640, 360, 30)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let error = loop {
        ensure!(
            Instant::now() < deadline,
            "unsupported legacy color was not reported"
        );
        if let Err(error) = client.poll() {
            break error;
        }
    };
    assert!(error.to_string().contains("文字超清锐利模式"), "{error}");
    assert_eq!(client.close()?, CloseOutcome::Unconfirmed);
    server.join().expect("legacy fixture panicked")
}
