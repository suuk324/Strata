use std::io;
#[cfg(feature = "controller-wan")]
use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;
#[cfg(feature = "controller-wan")]
use std::{net::TcpStream, sync::Arc, time::Instant};

#[cfg(feature = "controller-wan")]
use anyhow::ensure;
use anyhow::{Context, Result};

#[cfg(feature = "controller-wan")]
use crate::turn::{encode_turn_tcp_frame, turn_tcp_frame_extent};

const POLL_WAIT: Duration = Duration::from_millis(12);
#[cfg(feature = "controller-wan")]
const CONNECT_LIMIT: Duration = Duration::from_secs(3);

pub(crate) enum TurnSocket {
    Udp(UdpSocket),
    #[cfg(feature = "controller-wan")]
    Stream(FramedTurnStream),
}

impl TurnSocket {
    pub(crate) fn udp(server: SocketAddr) -> Result<Self> {
        let bind = if server.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind).context("无法打开 TURN 连接")?;
        socket.connect(server).context("无法连接 TURN 服务器")?;
        socket.set_read_timeout(Some(POLL_WAIT))?;
        Ok(Self::Udp(socket))
    }

    #[cfg(feature = "controller-wan")]
    pub(crate) fn tcp(server: SocketAddr, stopped: &impl Fn() -> bool) -> Result<Self> {
        let socket = connect_tcp(server, stopped)?;
        socket.set_read_timeout(Some(POLL_WAIT))?;
        Ok(Self::Stream(FramedTurnStream::new(socket)))
    }

    #[cfg(feature = "controller-wan")]
    pub(crate) fn tls(
        server: SocketAddr,
        hostname: &str,
        stopped: &impl Fn() -> bool,
    ) -> Result<Self> {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self::tls_with_roots(server, hostname, roots, stopped)
    }

    #[cfg(feature = "controller-wan")]
    pub(crate) fn tls_with_roots(
        server: SocketAddr,
        hostname: &str,
        roots: rustls::RootCertStore,
        stopped: &impl Fn() -> bool,
    ) -> Result<Self> {
        let mut socket = connect_tcp(server, stopped)?;
        socket.set_read_timeout(Some(Duration::from_millis(150)))?;
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(hostname.to_owned())
            .context("TURN TLS 主机名无效")?;
        let mut session = rustls::ClientConnection::new(Arc::new(config), name)?;
        let deadline = Instant::now() + CONNECT_LIMIT;
        while session.is_handshaking() {
            ensure!(!stopped(), "连接已取消");
            ensure!(Instant::now() < deadline, "等待 TURN TLS 握手超时");
            if let Err(error) = session.complete_io(&mut socket) {
                if !may_wait(&error) {
                    return Err(error).context("TURN TLS 握手或证书验证失败");
                }
            }
        }
        socket.set_read_timeout(Some(POLL_WAIT))?;
        let stream = rustls::StreamOwned::new(session, socket);
        Ok(Self::Stream(FramedTurnStream::new(stream)))
    }

    pub(crate) fn reliable(&self) -> bool {
        match self {
            Self::Udp(_) => false,
            #[cfg(feature = "controller-wan")]
            Self::Stream(_) => true,
        }
    }

    pub(crate) fn send(&mut self, packet: &[u8]) -> Result<()> {
        match self {
            Self::Udp(socket) => {
                socket.send(packet)?;
                Ok(())
            }
            #[cfg(feature = "controller-wan")]
            Self::Stream(stream) => stream.send(packet),
        }
    }

    pub(crate) fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<usize>> {
        match self {
            Self::Udp(socket) => udp_recv(socket, buffer),
            #[cfg(feature = "controller-wan")]
            Self::Stream(stream) => stream.recv(buffer),
        }
    }
}

pub(crate) fn udp_recv(socket: &UdpSocket, buffer: &mut [u8]) -> Result<Option<usize>> {
    match socket.recv(buffer) {
        Ok(length) => Ok(Some(length)),
        Err(error) if may_wait(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn may_wait(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(feature = "controller-wan")]
fn connect_tcp(server: SocketAddr, stopped: &impl Fn() -> bool) -> Result<TcpStream> {
    ensure!(!stopped(), "连接已取消");
    let socket =
        TcpStream::connect_timeout(&server, CONNECT_LIMIT).context("无法连接 TURN 服务器")?;
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(Duration::from_millis(250)))?;
    Ok(socket)
}

#[cfg(feature = "controller-wan")]
trait TurnIo: Read + Write + Send {}
#[cfg(feature = "controller-wan")]
impl<T: Read + Write + Send> TurnIo for T {}

#[cfg(feature = "controller-wan")]
pub(crate) struct FramedTurnStream {
    connection: Box<dyn TurnIo>,
    pending: Vec<u8>,
}

#[cfg(feature = "controller-wan")]
impl FramedTurnStream {
    fn new(connection: impl TurnIo + 'static) -> Self {
        Self {
            connection: Box::new(connection),
            pending: Vec::with_capacity(4096),
        }
    }

    fn send(&mut self, packet: &[u8]) -> Result<()> {
        self.connection.write_all(&encode_turn_tcp_frame(packet))?;
        self.connection.flush()?;
        Ok(())
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<usize>> {
        if let Some(length) = self.extract(buffer)? {
            return Ok(Some(length));
        }
        let mut incoming = [0; 4096];
        match self.connection.read(&mut incoming) {
            Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "TURN stream closed").into()),
            Ok(length) => {
                self.pending.extend_from_slice(&incoming[..length]);
                self.extract(buffer)
            }
            Err(error) if may_wait(&error) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn extract(&mut self, buffer: &mut [u8]) -> Result<Option<usize>> {
        let Some((length, total)) = turn_tcp_frame_extent(&self.pending)? else {
            return Ok(None);
        };
        if length > buffer.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized TURN frame").into());
        }
        if self.pending.len() < total {
            return Ok(None);
        }
        buffer[..length].copy_from_slice(&self.pending[..length]);
        self.pending.drain(..total);
        Ok(Some(length))
    }
}

#[cfg(all(test, feature = "controller-wan"))]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    struct Chunks(VecDeque<Result<Vec<u8>, io::Error>>);

    impl Read for Chunks {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let bytes = self.0.pop_front().expect("unexpected socket read")?;
            buffer[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    impl Write for Chunks {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn timeout_preserves_partial_frames_and_consumes_only_padding() -> Result<()> {
        let mut socket = FramedTurnStream::new(Chunks(VecDeque::from([
            Ok(vec![0x40, 1, 0]),
            Err(io::ErrorKind::TimedOut.into()),
            Ok(vec![3, 1, 2, 3, 0, 0x40, 1, 0, 1, 4, 0, 0, 0]),
        ])));
        let mut data = [0; 32];
        assert_eq!(socket.recv(&mut data)?, None);
        assert_eq!(socket.recv(&mut data)?, None);
        assert_eq!(socket.recv(&mut data)?, Some(7));
        assert_eq!(&data[..7], &[0x40, 1, 0, 3, 1, 2, 3]);
        assert_eq!(socket.recv(&mut data)?, Some(5));
        assert_eq!(&data[..5], &[0x40, 1, 0, 1, 4]);
        Ok(())
    }

    #[test]
    fn rejects_malformed_or_oversized_frames_before_reading_the_body() -> Result<()> {
        let mut malformed =
            FramedTurnStream::new(Chunks(VecDeque::from([Ok(vec![0xc0, 1, 0, 0])])));
        let mut oversized =
            FramedTurnStream::new(Chunks(VecDeque::from([Ok(vec![0x40, 1, 0xff, 0xff])])));
        let mut output = [0; 4096];
        for socket in [&mut malformed, &mut oversized] {
            let error = socket.recv(&mut output).unwrap_err();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidData
            );
        }
        Ok(())
    }
}
