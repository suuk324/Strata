use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::Instant;

use anyhow::{Context, Result};

use super::{AssistEvent, AssistHost, Datagram};
use crate::crypto::HostIdentity;

pub struct AssistSocket {
    host: AssistHost,
    socket: UdpSocket,
}

impl AssistSocket {
    pub fn bind(address: SocketAddr, name: String, input_supported: bool) -> Result<Self> {
        let socket = UdpSocket::bind(address).context("无法启动局域网协助")?;
        socket.set_nonblocking(true)?;
        let host = AssistHost::new(HostIdentity::generate(), name, input_supported, Instant::now());
        Ok(Self { host, socket })
    }

    pub fn address(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    pub fn pin(&self) -> &str {
        self.host.pin()
    }

    pub fn fingerprint(&self) -> String {
        self.host.fingerprint()
    }

    pub fn poll(&mut self) -> Result<Vec<AssistEvent>> {
        let mut buffer = [0; 4096];
        let mut events = Vec::new();
        for _ in 0..32 {
            match self.socket.recv_from(&mut buffer) {
                Ok((length, from)) => {
                    let (datagrams, changes) = self.host.receive(from, &buffer[..length], Instant::now())?;
                    send(&self.socket, datagrams)?;
                    events.extend(changes);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if peer_unreachable(&error) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let (datagrams, changes) = self.host.tick(Instant::now())?;
        send(&self.socket, datagrams)?;
        events.extend(changes);
        Ok(events)
    }

    pub fn approve(&mut self, session_id: u32, allow_input: bool) -> Result<bool> {
        let Some(datagrams) = self.host.approve(session_id, allow_input, Instant::now())? else {
            return Ok(false);
        };
        send(&self.socket, datagrams)?;
        Ok(true)
    }

    pub fn deny(&mut self, session_id: u32) -> Result<bool> {
        let Some(datagrams) = self.host.deny(session_id, Instant::now())? else {
            return Ok(false);
        };
        send(&self.socket, datagrams)?;
        Ok(true)
    }

    pub fn input(&mut self, enabled: bool) -> Result<()> {
        send(&self.socket, self.host.set_input_allowed(enabled, Instant::now())?)
    }

    pub fn video_size(&mut self, width: u32, height: u32) -> Result<()> {
        self.host.set_video_size(width, height)
    }

    pub fn video(&mut self, frame: u32, timestamp: u64, key: bool, bytes: &[u8]) -> Result<()> {
        send(&self.socket, self.host.video(frame, timestamp, key, bytes)?)
    }

    pub fn stop(&mut self) -> Result<()> {
        send(&self.socket, self.host.stop(Instant::now())?)
    }
}

fn send(socket: &UdpSocket, datagrams: Vec<Datagram>) -> Result<()> {
    for (peer, packet) in datagrams {
        if let Err(error) = socket.send_to(&packet, peer) {
            if error.kind() != io::ErrorKind::WouldBlock && !peer_unreachable(&error) {
                return Err(error.into());
            }
        }
    }
    Ok(())
}

fn peer_unreachable(error: &io::Error) -> bool {
    // A UDP peer may close just before receiving the final ACK. Windows
    // reports its ICMP error on this shared, still usable listener.
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::client::session::{CloseOutcome, ConnectionIdentity, Credential, StreamClient, StreamEvent};
    use crate::media::InputEvent;

    #[test]
    fn cancel_while_waiting_clears_the_owners_request() -> Result<()> {
        let mut host = AssistSocket::bind("127.0.0.1:0".parse()?, "isolated phone".into(), true)?;
        let address = host.address()?;
        let fingerprint = host.fingerprint();
        let pin = host.pin().to_owned();
        let owner = thread::spawn(move || -> Result<()> {
            let mut requested = None;
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                for event in host.poll()? {
                    match event {
                        AssistEvent::Request { session_id, .. } => requested = Some(session_id),
                        AssistEvent::RequestEnded { session_id } => {
                            assert_eq!(requested, Some(session_id));
                            assert!(!host.approve(session_id, true)?);
                            return Ok(());
                        }
                        unexpected => anyhow::bail!("unexpected event: {unexpected:?}"),
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            anyhow::bail!("owner request remained after cancellation");
        });
        let stopped = Cell::new(false);
        let result = StreamClient::connect_reporting(
            address,
            ConnectionIdentity {
                client_id: "test-cancel-wait",
                client_name: "Isolated viewer",
                platform: "windows",
                host_fingerprint: &fingerprint,
                pinned_host_identity: None,
            },
            Credential::Pin(&pin),
            || stopped.get(),
            |_| stopped.set(true),
        );
        assert_eq!(result.err().map(|error| error.to_string()).as_deref(), Some("连接已取消"));
        owner.join().expect("isolated owner panicked")
    }

    #[test]
    fn paired_assistance_keeps_video_after_owner_revokes_input() -> Result<()> {
        let mut host = AssistSocket::bind("127.0.0.1:0".parse()?, "isolated mobile host".into(), true)?;
        host.video_size(640, 360)?;
        let address = host.address()?;
        let fingerprint = host.fingerprint();
        let pin = host.pin().to_owned();
        let frame = vec![0x51; 2400];
        let expected_frame = frame.clone();
        let (authorized_input, wait_for_input) = mpsc::channel();
        let owner = thread::spawn(move || -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut first = true;
            while Instant::now() < deadline {
                for event in host.poll()? {
                    match event {
                        AssistEvent::Request { session_id, .. } => assert!(host.approve(session_id, false)?),
                        AssistEvent::Keyframe if first => {
                            host.video(1, 1, true, &frame)?;
                            host.input(true)?;
                            first = false;
                        }
                        AssistEvent::Input(events) => {
                            assert!(events.iter().any(|event| matches!(
                                event, InputEvent::MouseMoveAbs { x_norm: 111, y_norm: 222 }
                            )));
                            host.input(false)?;
                            host.video(2, 2, true, &frame)?;
                            authorized_input.send(())?;
                        }
                        AssistEvent::Ended => return Ok(()),
                        AssistEvent::Keyframe | AssistEvent::Started | AssistEvent::RequestEnded { .. } => {}
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            anyhow::bail!("the isolated owner did not receive a confirmed close");
        });

        let mut owner_prompt = None;
        let mut viewer = StreamClient::connect_reporting(
            address,
            ConnectionIdentity {
                client_id: "test-viewer",
                client_name: "Isolated viewer",
                platform: "windows",
                host_fingerprint: &fingerprint,
                pinned_host_identity: None,
            },
            Credential::Pin(&pin),
            || false,
            |notice| owner_prompt = Some(notice.to_owned()),
        )?;
        assert_eq!(owner_prompt.as_deref(), Some("等待机主批准本次协助"));
        assert!(!viewer.allow_input());
        viewer.start(640, 360, 30)?;
        let (mut first_frame, mut sent_input, mut revoked, mut later_frame) = (false, false, false, false);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            for event in viewer.poll()? {
                match event {
                    StreamEvent::Frame(received) => {
                        assert_eq!(received.data, expected_frame);
                        first_frame |= received.id == 1;
                        later_frame |= received.id == 2;
                    }
                    StreamEvent::InputPermission(false) if sent_input => revoked = true,
                    _ => {}
                }
            }
            if first_frame && viewer.allow_input() && !sent_input {
                viewer.move_pointer(111, 222)?;
                sent_input = true;
            }
            if revoked && later_frame {
                assert!(!viewer.allow_input());
                viewer.move_pointer(333, 444)?;
                assert_eq!(viewer.close()?, CloseOutcome::Confirmed);
                wait_for_input.recv_timeout(Duration::from_secs(1))?;
                return owner.join().expect("isolated owner panicked");
            }
        }
        anyhow::bail!("the viewer did not receive video before and after the owner revoked input")
    }
}
