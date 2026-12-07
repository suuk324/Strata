use super::*;
use crate::*;
use futures_util::{SinkExt, StreamExt};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use strata_core::rtc::{MediaKind, MediaTime};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

const CONNECTED: u32 = 1;
const VIDEO: u32 = 2;
const AUDIO: u32 = 4;
const CONTROL_IN: u32 = 8;
const ROUTE: u32 = 16;
const RECONNECTING: u32 = 32;
const INPUT_IN: u32 = 64;

extern "C" fn event(context: *mut c_void, kind: u32, bytes: *const u8, count: usize) {
    let data = unsafe { std::slice::from_raw_parts(bytes, count) };
    let flags = unsafe { &*context.cast::<AtomicU32>() };
    let flag = match kind {
        2 => match serde_json::from_slice::<Value>(data).unwrap()["state"].as_str() {
            Some("connected") => CONNECTED,
            Some("reconnecting") => RECONNECTING,
            _ => 0,
        },
        3 => ROUTE,
        4 if data == b"control echo" => CONTROL_IN,
        6 if data == b"input echo" => INPUT_IN,
        _ => 0,
    };
    flags.fetch_or(flag, Ordering::Release);
}

extern "C" fn video(
    context: *mut c_void,
    data: *const u8,
    len: usize,
    codec: u32,
    _: u8,
    _: u64,
    _: u32,
    _: u32,
) {
    if codec == 264
        && unsafe { std::slice::from_raw_parts(data, len) }.ends_with(&[0x65, 0x88, 0x84, 0x21])
    {
        unsafe { &*context.cast::<AtomicU32>() }.fetch_or(VIDEO, Ordering::Release);
    }
}

extern "C" fn audio(context: *mut c_void, data: *const u8, len: usize) {
    if unsafe { std::slice::from_raw_parts(data, len) } == [0xfc, 0xff, 0xfe] {
        unsafe { &*context.cast::<AtomicU32>() }.fetch_or(AUDIO, Ordering::Release);
    }
}

#[tokio::test]
async fn c_abi_group_proof_media_data_and_restart_over_udp() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("ws://{}", listener.local_addr()?);
    let secret = GroupSecret::generate();
    let code = secret.code();
    let flags = Box::new(AtomicU32::new(0));
    let context = std::ptr::from_ref(flags.as_ref()).cast_mut().cast();
    let handle = unsafe {
        strata_group_start(
            code.as_ptr(),
            code.len(),
            endpoint.as_ptr(),
            endpoint.len(),
            b"client".as_ptr(),
            6,
            Callbacks {
                event: Some(event),
                video: Some(video),
                audio: Some(audio),
            },
            context,
        )
    };
    struct Destroy(u64);
    impl Drop for Destroy {
        fn drop(&mut self) {
            strata_group_destroy(self.0);
        }
    }
    let guard = Destroy(handle);
    assert_ne!(handle, 0);
    assert_eq!(
        unsafe { strata_rtc_connect(handle, b"host".as_ptr(), 4) },
        1
    );
    tokio::time::timeout(
        Duration::from_secs(12),
        exercise(listener, &secret, &flags, handle),
    )
    .await??;
    drop(guard);
    assert_eq!(strata_rtc_network_changed(handle), 0);
    Ok(())
}

async fn exercise(
    listener: TcpListener,
    secret: &GroupSecret,
    flags: &AtomicU32,
    handle: u64,
) -> Result<()> {
    let mut ws = accept_async(listener.accept().await?.0).await?;
    let mut udp = UdpSocket::bind("127.0.0.1:0").await?;
    let mut peer = Peer::new(Instant::now(), false);
    peer.add_local(Candidate::host(udp.local_addr()?, "udp")?);
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    let mut incoming = [0; 2048];
    let mut media = HashMap::new();
    let mut control = None;
    let mut input = None;
    let mut authenticated = false;
    let mut restart = false;
    let mut sent_input = false;
    let mut frames = 0u64;
    let challenge = [7u8; 32];
    let mut session_id = String::new();
    loop {
        tokio::select! {
            packet = udp.recv_from(&mut incoming) => {
                let (n, from) = packet?;
                let _ = peer.receive(Instant::now(), from, udp.local_addr()?, &incoming[..n]);
            }
            message = ws.next() => {
                let message = message.context("client hung up")??;
                if let Message::Text(text) = message {
                    let msg: Value = serde_json::from_str(&text)?;
                    session_id = msg["session_id"].as_str().context("session")?.to_owned();
                    let ciphertext = msg["ciphertext"].as_str().context("ciphertext")?;
                    let context = EnvelopeContext::Signal { sender: "client", recipient: "host", session: &session_id };
                    let response = match secret.open::<Signal>(&context, ciphertext)? {
                        Signal::Offer { sdp } => Some(Signal::Answer { sdp: peer.answer(&sdp)? }),
                        Signal::Restart { sdp } => {
                            // Change the host candidate's port while the C client keeps its socket.
                            udp = UdpSocket::bind("127.0.0.1:0").await?;
                            let answer = peer.answer(&sdp)?;
                            let candidate = Candidate::host(udp.local_addr()?, "udp")?;
                            peer.add_local(candidate.clone());
                            ws.send(reply(secret, &session_id, Signal::Answer { sdp: answer })?).await?;
                            Some(Signal::Candidate { candidate: candidate.to_sdp_string(), username_fragment: None })
                        }
                        Signal::Candidate { candidate, .. } => {
                            peer.add_remote(Candidate::from_sdp_string(&candidate)?);
                            None
                        }
                        _ => None,
                    };
                    if let Some(response) = response {
                        ws.send(reply(secret, &session_id, response)?).await?;
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                peer.timeout(now)?;
                if authenticated && frames < 1000 {
                    frames += 1;
                    let time = MediaTime::from_micros(frames * 10_000);
                    if let Some(&mid) = media.get(&MediaKind::Video) {
                        peer.write_media(mid, Codec::H264, now, time, vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21])?;
                    }
                    if let Some(&mid) = media.get(&MediaKind::Audio) {
                        peer.write_media(mid, Codec::Opus, now, time, vec![0xfc, 0xff, 0xfe])?;
                    }
                }
                loop {
                    match peer.poll()? {
                        Output::Timeout(_) => break,
                        Output::Transmit(tx) if tx.source == udp.local_addr()? && tx.destination.is_ipv4() => { let _ = udp.send_to(&tx.contents, tx.destination).await; }
                        Output::Event(Event::MediaAdded(track)) => { media.insert(track.kind, track.mid); }
                        Output::Event(Event::ChannelOpen(id, label)) if label == CONTROL => {
                            control = Some(id);
                            let value = json!({"type":"challenge","challenge":URL_SAFE_NO_PAD.encode(challenge)});
                            assert!(peer.write_channel(id, false, value.to_string().as_bytes())?);
                        }
                        Output::Event(Event::ChannelOpen(id, label)) if label == INPUT => input = Some(id),
                        Output::Event(Event::ChannelData(data)) if control == Some(data.id) && !authenticated => {
                            let value: Value = serde_json::from_slice(&data.data)?;
                            let proof = URL_SAFE_NO_PAD.decode(value["proof"].as_str().context("proof")?)?;
                            ensure!(secret.verify_proof("client", "host", &session_id, &challenge, &proof));
                            let proof = URL_SAFE_NO_PAD.encode(secret.proof("host", "client", &session_id, &challenge));
                            let value = json!({"type":"authenticated","proof":proof});
                            assert!(peer.write_channel(data.id, false, value.to_string().as_bytes())?);
                            authenticated = true;
                        }
                        Output::Event(Event::ChannelData(data)) if control == Some(data.id) && data.data == b"control" => {
                            assert!(peer.write_channel(data.id, false, b"control echo")?);
                        }
                        Output::Event(Event::ChannelData(data)) if input == Some(data.id) && data.data == b"input" => {
                            assert!(peer.write_channel(data.id, false, b"input echo")?);
                        }
                        _ => {}
                    }
                }
                let observed = flags.load(Ordering::Acquire);
                if observed & CONNECTED != 0 && !sent_input {
                    assert_eq!(unsafe { strata_rtc_send_control(handle, b"control".as_ptr(), 7) }, 1);
                    assert_eq!(unsafe { strata_rtc_send_input(handle, b"input".as_ptr(), 5) }, 1);
                    sent_input = true;
                }
                let required = CONNECTED | CONTROL_IN | INPUT_IN | VIDEO | AUDIO | ROUTE;
                if !restart && observed & required == required {
                    flags.store(0, Ordering::Release);
                    assert_eq!(strata_rtc_network_changed(handle), 1);
                    restart = true;
                } else if restart && observed & (RECONNECTING | CONNECTED | VIDEO) == RECONNECTING | CONNECTED | VIDEO {
                    return Ok(());
                }
            }
        }
    }
}

fn reply(secret: &GroupSecret, id: &str, signal: Signal) -> Result<Message> {
    let context = EnvelopeContext::Signal {
        sender: "host",
        recipient: "client",
        session: id,
    };
    Ok(Message::Text(
        json!({"type":"rtc_signal","device_id":"host","target_device_id":"client",
        "session_id":id,"ciphertext":secret.seal(&context, &signal)?})
        .to_string(),
    ))
}
