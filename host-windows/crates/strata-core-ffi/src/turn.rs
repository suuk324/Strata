use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use lumadesk_proto::turn::*;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const HOST: &str = "turn.cloudflare.com";
const LIFETIME: u32 = 600;

pub enum Event {
    Allocated(SocketAddr),
    Packet(SocketAddr, Vec<u8>),
}

pub struct Relay {
    pub address: Option<SocketAddr>,
    outbound: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    pub incoming: mpsc::Receiver<Event>,
    task: tokio::task::JoinHandle<()>,
}

impl Relay {
    pub fn start(username: String, password: String) -> Self {
        let (outbound, tx) = mpsc::channel(64);
        let (rx, incoming) = mpsc::channel(64);
        let task = tokio::spawn(async move {
            let mut allocated = None;
            for attempt in 0..2 {
                if let Ok(Ok(res)) = tokio::time::timeout(
                    Duration::from_secs(6),
                    allocate(&username, &password),
                )
                .await
                {
                    allocated = Some(res);
                    break;
                }
                if attempt == 0 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
            let Some((stream, auth, address, lifetime)) = allocated else {
                return;
            };
            if rx.send(Event::Allocated(address)).await.is_ok() {
                let _ = relay(stream, &auth, lifetime, tx, rx).await;
            }
        });
        Self {
            address: None,
            outbound,
            incoming,
            task,
        }
    }

    pub fn send(&self, peer: SocketAddr, data: &[u8]) {
        if !is_turn_relayable_ip(peer.ip()) {
            return;
        }
        let _ = self.outbound.try_send((peer, data.to_vec()));
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Credentials {
    username: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
}

impl Credentials {
    fn auth(&self) -> TurnAuthContext<'_> {
        TurnAuthContext {
            username: &self.username,
            realm: &self.realm,
            nonce: &self.nonce,
            ha1_key: &self.key,
        }
    }
}

type TlsStream = tokio_rustls::client::TlsStream<TcpStream>;

#[allow(deprecated)]
async fn allocate(
    username: &str,
    password: &str,
) -> Result<(TlsStream, Credentials, SocketAddr, u32)> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    })
    .with_no_client_auth();
    let socket = TcpStream::connect((HOST, 443)).await?;
    socket.set_nodelay(true)?;
    let mut stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(rustls::pki_types::ServerName::try_from(HOST)?, socket)
        .await?;

    let tx = new_tx_id();
    stream
        .write_all(&build_allocate_request(&tx, LIFETIME, None))
        .await?;
    let Some(TurnMessage::ErrorResponse {
        msg_type: MSG_ALLOCATE_ERR,
        tx_id,
        code: 401,
        realm: Some(realm),
        nonce: Some(nonce),
        ..
    }) = parse_turn_message(&frame(&mut stream).await?)
    else {
        bail!("TURN allocation did not return a credential challenge");
    };
    ensure!(tx_id == tx, "unexpected TURN challenge");
    let auth = Credentials {
        username: username.into(),
        key: compute_turn_ha1(username, &realm, password),
        realm,
        nonce,
    };
    let tx = new_tx_id();
    stream
        .write_all(&build_allocate_request(&tx, LIFETIME, Some(&auth.auth())))
        .await?;
    let resp = frame(&mut stream).await?;
    let Some(TurnMessage::AllocateSuccess {
        tx_id,
        relayed_addr,
        lifetime_secs,
    }) = parse_authenticated_message(&resp, &auth.key)
        .or_else(|| parse_turn_message(&resp))
    else {
        bail!("TURN allocation rejected");
    };
    ensure!(
        tx_id == tx && lifetime_secs > 0,
        "unexpected TURN allocation"
    );
    Ok((stream, auth, relayed_addr, lifetime_secs))
}

async fn frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let mut header = [0; 20];
    reader.read_exact(&mut header).await?;
    let (len, _) = turn_tcp_frame_extent(&header)?.context("missing STUN header")?;
    ensure!(
        len >= header.len() && header[0] & 0xc0 == 0,
        "unexpected TURN stream packet"
    );
    let mut bytes = Vec::from(header);
    bytes.resize(len, 0);
    reader.read_exact(&mut bytes[20..]).await?;
    Ok(bytes)
}

async fn relay(
    stream: TlsStream,
    auth: &Credentials,
    lifetime: u32,
    mut outbound: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    incoming: mpsc::Sender<Event>,
) -> Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let receive = async {
        loop {
            if let Some(TurnMessage::DataIndication { peer_addr, data }) =
                parse_turn_message(&frame(&mut reader).await?)
            {
                incoming.send(Event::Packet(peer_addr, data)).await?;
            }
        }
    };
    let send = async {
        // Keepalive every <=90s to avoid Cloudflare TURN-TLS443 ~2-minute idle early eof.
        let interval = Duration::from_secs(u64::from(lifetime).div_ceil(2).clamp(1, 90));
        let mut refresh =
            tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        let mut permissions: HashMap<IpAddr, Instant> = HashMap::new();
        loop {
            tokio::select! {
                _ = refresh.tick() => {
                    writer.write_all(&build_refresh_request(&new_tx_id(), LIFETIME, &auth.auth())).await?;
                }
                packet = outbound.recv() => {
                    let Some((peer, data)) = packet else { return Ok(()); };
                    if !is_turn_relayable_ip(peer.ip()) {
                        continue;
                    }
                    let now = Instant::now();
                    if permissions.get(&peer.ip()).is_none_or(|expiry| *expiry <= now) {
                        writer.write_all(&build_create_permission_request(&new_tx_id(), peer.ip(), &auth.auth())).await?;
                        permissions.insert(peer.ip(), now + Duration::from_secs(120));
                    }
                    writer.write_all(&build_send_indication(peer, &data)).await?;
                }
            }
        }
    };
    tokio::select! { result = receive => result, result = send => result }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn client_relay_filters_non_relayable_targets() {
        let (tx, mut rx) = mpsc::channel(16);
        let test_relay = Relay {
            address: Some("198.51.100.10:50000".parse().unwrap()),
            outbound: tx,
            incoming: mpsc::channel(1).1,
            task: tokio::spawn(async {}),
        };
        for blocked in [
            "192.168.1.20:47990",
            "10.0.0.5:47990",
            "172.16.8.9:47990",
            "127.0.0.1:47990",
            "169.254.1.2:47990",
            "[fe80::1]:47990",
            "[fd00::1]:47990",
            "[2001:db8::1]:47990",
        ] {
            test_relay.send(blocked.parse().unwrap(), b"blocked");
        }
        test_relay.send("203.0.113.42:47990".parse().unwrap(), b"public");
        let (peer, data) = rx.recv().await.unwrap();
        assert_eq!(peer, "203.0.113.42:47990".parse::<SocketAddr>().unwrap());
        assert_eq!(data, b"public");
        assert!(rx.try_recv().is_err());
    }
}
