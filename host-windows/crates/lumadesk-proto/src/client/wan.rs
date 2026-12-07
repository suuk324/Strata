//! Optional controller fallback through the host's existing paired signaling route.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{client_tls_with_config, Error as WsError, Message, WebSocket};

use super::session::{ConnectionIdentity, Credential, HostUnreachable, StreamClient};
use super::turn_relay::{TurnRelay, TurnUnavailable};
use super::turn_socket::TurnSocket;
use crate::crypto::random_bytes;
use crate::signaling::{
    derive_hidden_topic, mqtt311, now_unix, open_signal_envelope, seal_client_punch_offer,
    EncryptedSignalEnvelope, SignalEndpointBeacon, SignalPunchOffer, DEFAULT_EMQX_WSS_URL,
};
use crate::DEFAULT_MEDIA_PORT;

const SIGNAL_LIMIT: Duration = Duration::from_secs(8);
const MAX_SIGNAL_PACKET: usize = 64 * 1024;

pub fn connect_with_fallback(
    direct: Result<SocketAddr>,
    identity: ConnectionIdentity<'_>,
    credential: Credential<'_>,
    relay_device_code: Option<&str>,
    stopped: impl Fn() -> bool,
    mut notice: impl FnMut(&str),
) -> Result<StreamClient> {
    let unavailable = match direct {
        Ok(address) => match StreamClient::connect_reporting(
            address,
            identity,
            credential,
            &stopped,
            &mut notice,
        ) {
            Ok(client) => return Ok(client),
            Err(error) if error.downcast_ref::<HostUnreachable>().is_some() => error,
            Err(error) => return Err(error),
        },
        Err(error) => error,
    };
    let Some(code) = relay_device_code else {
        return Err(unavailable);
    };
    notice("正在读取已配对电脑的外网地址");
    connect_from_beacon(identity, credential, code, stopped, notice, true)
}

pub(crate) fn connect_using_relay(
    identity: ConnectionIdentity<'_>,
    credential: Credential<'_>,
    code: &str,
    stopped: impl Fn() -> bool,
    notice: impl FnMut(&str),
) -> Result<StreamClient> {
    connect_from_beacon(identity, credential, code, stopped, notice, false)
}

fn connect_from_beacon(
    identity: ConnectionIdentity<'_>,
    credential: Credential<'_>,
    code: &str,
    stopped: impl Fn() -> bool,
    mut notice: impl FnMut(&str),
    try_ipv6: bool,
) -> Result<StreamClient> {
    let Some(host_key) = identity.pinned_host_identity else {
        return Err(anyhow!("请先在局域网配对，再使用中继"));
    };
    ensure!(
        code.len() == 9 && code.bytes().all(|byte| byte.is_ascii_digit()),
        "缺少已配对电脑的设备码"
    );
    ensure!(!stopped(), "连接已取消");

    let mut broker = Broker::connect(DEFAULT_EMQX_WSS_URL, &stopped)?;
    let topic = derive_hidden_topic(&host_key, code);
    let beacon = broker.read_beacon(&topic, &host_key, code, &stopped)?;
    if try_ipv6 {
        let public_ipv6 = |ip: &std::net::Ipv6Addr| ip.segments()[0] & 0xe000 == 0x2000;
        for ip in beacon.ipv6_addrs.iter().filter_map(|address| address.parse().ok()).filter(public_ipv6).take(2) {
            ensure!(!stopped(), "连接已取消");
            let Ok(socket) = UdpSocket::bind("[::]:0") else { break };
            if socket.connect((ip, beacon.media_port)).is_err() {
                continue;
            }
            let Ok(source) = socket.local_addr() else { continue };
            if !matches!(source.ip(), IpAddr::V6(ip) if public_ipv6(&ip)) {
                continue;
            }

            notice("正在尝试公网 IPv6 双向直连");
            broker.announce(&topic, &host_key, code, identity.client_id, source)?;
            match StreamClient::connect_direct_socket(socket, identity, credential, &stopped, &mut notice) {
                Ok(client) => return Ok(client),
                Err(error) if error.downcast_ref::<HostUnreachable>().is_some() => {}
                Err(error) => return Err(error),
            }
        }
    }
    let relay = open_relay(&beacon, &stopped, &mut notice)?;
    broker.announce(
        &topic,
        &host_key,
        code,
        identity.client_id,
        relay.relayed_addr(),
    )?;
    notice("已取得中继线路，正在连接电脑");
    StreamClient::connect_relayed(relay, identity, credential, stopped, notice)
}

pub fn resolve_address(value: &str) -> Result<SocketAddr> {
    if let Ok(address) = value.parse::<SocketAddr>() {
        return Ok(address);
    }
    if let Ok(ip) = value.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_MEDIA_PORT));
    }
    if value.contains(':') {
        value.to_socket_addrs()?.next()
    } else {
        (value, DEFAULT_MEDIA_PORT).to_socket_addrs()?.next()
    }
    .context("未找到电脑地址")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RelayTransport {
    Udp,
    Tcp,
    Tls,
}

#[derive(Debug, Eq, PartialEq)]
struct RelayEndpoint<'a> {
    hostname: &'a str,
    port: u16,
    transport: RelayTransport,
}

impl<'a> RelayEndpoint<'a> {
    fn parse(url: &'a str) -> Result<Self> {
        let url = url.trim();
        let (before_query, query) = url.split_once('?').unwrap_or((url, ""));
        let (transport, address) = if let Some(address) = before_query.strip_prefix("turns:") {
            ensure!(
                matches!(query, "" | "transport=tcp"),
                "TURN TLS 线路类型无效"
            );
            (RelayTransport::Tls, address)
        } else {
            let transport = match query {
                "" | "transport=udp" => RelayTransport::Udp,
                "transport=tcp" => RelayTransport::Tcp,
                _ => bail!("TURN 线路类型无效"),
            };
            (
                transport,
                before_query.strip_prefix("turn:").unwrap_or(before_query),
            )
        };
        let default_port = if transport == RelayTransport::Tls {
            5349
        } else {
            3478
        };
        let address = address.strip_prefix("//").unwrap_or(address);
        let (hostname, port) = if let Some(bracketed) = address.strip_prefix('[') {
            let (host, tail) = bracketed.split_once(']').context("TURN IPv6 地址无效")?;
            ensure!(
                host.parse::<std::net::Ipv6Addr>().is_ok(),
                "TURN IPv6 地址无效"
            );
            let port = if tail.is_empty() {
                default_port
            } else {
                tail.strip_prefix(':').context("TURN 端口无效")?.parse()?
            };
            (host, port)
        } else if address.parse::<std::net::Ipv6Addr>().is_ok() {
            (address, default_port)
        } else if let Some((host, port)) = address.split_once(':') {
            (host, port.parse()?)
        } else {
            (address, default_port)
        };
        ensure!(
            !hostname.is_empty()
                && port != 0
                && (hostname.parse::<IpAddr>().is_ok()
                    || hostname
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')),
            "TURN 地址或端口无效"
        );
        Ok(Self {
            hostname,
            port,
            transport,
        })
    }

    fn addresses(&self) -> Result<Vec<SocketAddr>> {
        let mut addresses: Vec<_> = (self.hostname, self.port).to_socket_addrs()?.collect();
        addresses.sort_by_key(|address| address.is_ipv6());
        ensure!(!addresses.is_empty(), "TURN 地址无法解析");
        Ok(addresses)
    }

    fn open(
        &self,
        peer: SocketAddr,
        ice: &crate::turn::TurnIceCredentials,
        stopped: &impl Fn() -> bool,
    ) -> Result<TurnRelay> {
        ensure!(!stopped(), "连接已取消");
        let mut addresses = self.addresses()?.into_iter();
        let server = addresses.next().context("TURN 地址无法解析")?;
        let socket = self.connect(server, stopped).or_else(|error| {
            // If DNS advertises a second address family, allow that family
            // after a transport failure. Certificate errors stay terminal.
            if error.downcast_ref::<io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::NetworkUnreachable
                        | io::ErrorKind::AddrNotAvailable
                )
            }) {
                if let Some(other) =
                    addresses.find(|candidate| candidate.is_ipv4() != server.is_ipv4())
                {
                    return self.connect(other, stopped);
                }
            }
            Err(error)
        })?;
        TurnRelay::open_on(socket, peer, &ice.username, &ice.credential, stopped)
    }

    fn connect(&self, server: SocketAddr, stopped: &impl Fn() -> bool) -> Result<TurnSocket> {
        match self.transport {
            RelayTransport::Udp => TurnSocket::udp(server),
            RelayTransport::Tcp => TurnSocket::tcp(server, stopped),
            RelayTransport::Tls => TurnSocket::tls(server, self.hostname, stopped),
        }
    }
}

fn open_relay(
    beacon: &SignalEndpointBeacon,
    stopped: &impl Fn() -> bool,
    notice: &mut impl FnMut(&str),
) -> Result<TurnRelay> {
    let peer: SocketAddr = beacon
        .turn_relay_addr
        .as_deref()
        .context("已配对电脑未提供中继地址")?
        .parse()
        .context("已配对电脑提供的中继地址无效")?;
    let ice = beacon
        .turn_ice
        .as_ref()
        .context("已配对电脑未提供中继凭据")?;
    let endpoint = RelayEndpoint::parse(&ice.turn_url)?;
    match endpoint.open(peer, ice, stopped) {
        Err(error)
            if endpoint.transport == RelayTransport::Udp
                && (error.downcast_ref::<TurnUnavailable>().is_some()
                    || error.downcast_ref::<io::Error>().is_some()) =>
        {
            ensure!(!stopped(), "连接已取消");
            notice("UDP 中继不可达，正在尝试同一服务器的 TLS 443");
            RelayEndpoint {
                hostname: endpoint.hostname,
                port: 443,
                transport: RelayTransport::Tls,
            }
            .open(peer, ice, stopped)
        }
        result => result,
    }
}

struct Broker {
    websocket: WebSocket<MaybeTlsStream<TcpStream>>,
    incoming: Vec<u8>,
}

impl Broker {
    fn connect(url: &str, stopped: &impl Fn() -> bool) -> Result<Self> {
        let mut request = url.into_client_request()?;
        #[cfg(not(test))]
        ensure!(request.uri().scheme_str() == Some("wss"), "信令需要 WSS");
        let host = request.uri().host().context("信令地址无效")?;
        let port = request.uri().port_u16().unwrap_or(443);
        let mut stream = None;
        let deadline = Instant::now() + SIGNAL_LIMIT;
        for address in (host, port).to_socket_addrs()? {
            ensure!(!stopped(), "连接已取消");
            if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                if let Ok(socket) =
                    TcpStream::connect_timeout(&address, remaining.min(Duration::from_secs(2)))
                {
                    stream = Some(socket);
                    break;
                }
            }
        }
        let stream = stream.context("无法连接既有信令服务")?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let timeout_socket = stream.try_clone()?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
        let config = WebSocketConfig {
            max_message_size: Some(MAX_SIGNAL_PACKET),
            max_frame_size: Some(MAX_SIGNAL_PACKET),
            ..WebSocketConfig::default()
        };
        let (websocket, _) = client_tls_with_config(request, stream, Some(config), None)
            .map_err(|_| anyhow!("与信令服务建立安全连接失败"))?;
        timeout_socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        let mut broker = Self {
            websocket,
            incoming: Vec::new(),
        };
        let client_id = format!("strata-controller-{}", hex::encode(random_bytes::<8>()));
        broker.send(mqtt311::build_connect(&client_id))?;
        let acknowledgment = broker.next_packet(Instant::now() + SIGNAL_LIMIT, stopped)?;
        ensure!(
            matches!(acknowledgment.as_slice(), [0x20, 2, _, 0]),
            "信令服务拒绝 MQTT 连接"
        );
        Ok(broker)
    }

    fn send(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.websocket
            .send(Message::Binary(bytes))
            .context("发送信令失败")
    }

    fn next_packet(&mut self, deadline: Instant, stopped: &impl Fn() -> bool) -> Result<Vec<u8>> {
        loop {
            ensure!(!stopped(), "连接已取消");
            ensure!(Instant::now() < deadline, "等待已配对电脑的在线信息超时");
            if let Some(length) = mqtt_frame_length(&self.incoming)? {
                return Ok(self.incoming.drain(..length).collect());
            }
            match self.websocket.read() {
                Ok(Message::Binary(bytes)) => {
                    ensure!(
                        self.incoming.len() + bytes.len() <= MAX_SIGNAL_PACKET,
                        "信令包过大"
                    );
                    self.incoming.extend(bytes);
                }
                Ok(Message::Close(_)) => bail!("信令服务已断开"),
                Ok(_) => {}
                Err(WsError::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => bail!("读取电脑端信令失败"),
            }
        }
    }

    fn read_beacon(
        &mut self,
        topic: &str,
        host_key: &[u8; 32],
        code: &str,
        stopped: &impl Fn() -> bool,
    ) -> Result<SignalEndpointBeacon> {
        self.send(mqtt311::build_subscribe(1, topic))?;
        let deadline = Instant::now() + SIGNAL_LIMIT;
        loop {
            let packet = self.next_packet(deadline, stopped)?;
            if matches!(packet.as_slice(), [0x90, 3, 0, 1, 0x80]) {
                bail!("信令服务拒绝订阅已配对电脑");
            }
            if let Some((incoming_topic, bytes)) = mqtt311::extract_publish_payload(&packet) {
                if incoming_topic == topic {
                    if let Ok(beacon) = verified_beacon(&bytes, host_key, code) {
                        return Ok(beacon);
                    }
                }
            }
        }
    }

    fn announce(
        &mut self,
        topic: &str,
        host_key: &[u8; 32],
        code: &str,
        client_id: &str,
        address: SocketAddr,
    ) -> Result<()> {
        let offer = SignalPunchOffer {
            client_id: client_id.to_owned(),
            client_candidates: vec![address.to_string()],
            timestamp_unix: now_unix(),
            client_symmetric: false,
        };
        let envelope = seal_client_punch_offer(host_key, code, &offer)?;
        self.send(mqtt311::build_publish(
            &format!("{topic}/punch"),
            &serde_json::to_vec(&envelope)?,
            false,
        ))
    }
}

fn verified_beacon(bytes: &[u8], host_key: &[u8; 32], code: &str) -> Result<SignalEndpointBeacon> {
    let envelope: EncryptedSignalEnvelope = serde_json::from_slice(bytes)?;
    ensure!(envelope.v == 2, "不支持的信令版本");
    let beacon: SignalEndpointBeacon = open_signal_envelope(host_key, code, &envelope)?;
    ensure!(
        beacon.device_code == code && now_unix().abs_diff(beacon.timestamp_unix) <= 30,
        "已配对电脑的在线信息已失效"
    );
    Ok(beacon)
}

fn mqtt_frame_length(buffer: &[u8]) -> Result<Option<usize>> {
    let mut body = 0;
    for (index, &byte) in buffer.iter().skip(1).take(4).enumerate() {
        body += usize::from(byte & 0x7f) << (index * 7);
        ensure!(body + index + 2 <= MAX_SIGNAL_PACKET, "信令包过大");
        if byte & 0x80 == 0 {
            let total = body + index + 2;
            return Ok((total <= buffer.len()).then_some(total));
        }
    }
    ensure!(buffer.len() < 5, "MQTT 长度无效");
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use tungstenite::handshake::server::{Request, Response};

    use super::*;
    use crate::crypto::HostIdentity;
    use crate::signaling::{open_client_punch_offer, seal_signal_envelope};

    #[test]
    fn turn_urls_preserve_the_advertised_transport_and_port() -> Result<()> {
        assert_eq!(
            RelayEndpoint::parse("turn:relay.local?transport=udp")?,
            RelayEndpoint {
                hostname: "relay.local",
                port: 3478,
                transport: RelayTransport::Udp
            },
        );
        assert_eq!(
            RelayEndpoint::parse("turn:[::1]:43478?transport=tcp")?,
            RelayEndpoint {
                hostname: "::1",
                port: 43478,
                transport: RelayTransport::Tcp
            },
        );
        assert_eq!(
            RelayEndpoint::parse("turns:relay.local")?,
            RelayEndpoint {
                hostname: "relay.local",
                port: 5349,
                transport: RelayTransport::Tls
            },
        );
        assert!(RelayEndpoint::parse("turns:relay.local?transport=udp").is_err());
        assert!(RelayEndpoint::parse("turn:relay.local:0").is_err());
        assert!(RelayEndpoint::parse("turn:[relay.local]").is_err());
        Ok(())
    }

    #[test]
    fn broker_uses_the_paired_beacon_and_publishes_only_the_allocated_address() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = format!("ws://{}/mqtt", listener.local_addr()?);
        let code = "135792468";
        let host = HostIdentity::generate();
        let false_host = HostIdentity::generate();
        let key = host.public_bytes();
        let topic = derive_hidden_topic(&key, code);
        let expected_topic = topic.clone();
        let address: SocketAddr = "127.0.0.1:43001".parse()?;
        let server = thread::spawn(move || -> Result<()> {
            let (tcp, _) = listener.accept()?;
            tcp.set_read_timeout(Some(Duration::from_secs(4)))?;
            let mut ws =
                tungstenite::accept_hdr(tcp, |request: &Request, mut response: Response| {
                    assert_eq!(request.headers()["Sec-WebSocket-Protocol"], "mqtt");
                    response
                        .headers_mut()
                        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
                    Ok(response)
                })
                .map_err(|_| anyhow!("local fixture WebSocket upgrade failed"))?;
            assert_eq!(ws.read()?.into_data()[0], 0x10);
            ws.send(Message::Binary(vec![0x20, 2, 0, 0]))?;
            assert_eq!(
                ws.read()?.into_data(),
                mqtt311::build_subscribe(1, &expected_topic)
            );
            let mut beacon = SignalEndpointBeacon {
                device_code: code.into(),
                host_name: "authorized fixture".into(),
                media_port: 47990,
                ipv6_addrs: Vec::new(),
                stun_public_addr: None,
                lan_ipv4s: Vec::new(),
                mesh_ipv4s: Vec::new(),
                mac_addr: None,
                turn_relay_addr: Some("127.0.0.1:43002".into()),
                turn_ice: None,
                upnp_public_addr: None,
                timestamp_unix: now_unix(),
            };
            let publish = |owner, beacon: &SignalEndpointBeacon| -> Result<Vec<u8>> {
                let payload = serde_json::to_vec(&seal_signal_envelope(owner, code, beacon)?)?;
                Ok(mqtt311::build_publish(&expected_topic, &payload, true))
            };
            let bad_signature = publish(&false_host, &beacon)?;
            beacon.timestamp_unix = now_unix().saturating_sub(60);
            let stale = publish(&host, &beacon)?;
            beacon.device_code = "123456789".into();
            beacon.timestamp_unix = now_unix();
            let wrong_code = publish(&host, &beacon)?;
            beacon.device_code = code.into();
            let valid = publish(&host, &beacon)?;
            let joined = [
                vec![0x90, 3, 0, 1, 0],
                bad_signature,
                stale,
                wrong_code,
                valid,
            ]
            .concat();
            let (first, rest) = joined.split_at(joined.len() - 17);
            ws.send(Message::Binary(first.to_vec()))?;
            ws.send(Message::Binary(rest.to_vec()))?;

            let offer = ws.read()?.into_data();
            let (offer_topic, bytes) = mqtt311::extract_publish_payload(&offer).unwrap();
            assert_eq!(offer_topic, format!("{expected_topic}/punch"));
            let envelope: EncryptedSignalEnvelope = serde_json::from_slice(&bytes)?;
            let advertised = open_client_punch_offer(&key, code, &envelope)?;
            assert_eq!(advertised.client_id, "paired-client");
            assert_eq!(advertised.client_candidates, [address.to_string()]);
            Ok(())
        });

        let mut broker = Broker::connect(&endpoint, &|| false)?;
        let beacon = broker.read_beacon(&topic, &key, code, &|| false)?;
        assert_eq!(beacon.host_name, "authorized fixture");
        broker.announce(&topic, &key, code, "paired-client", address)?;
        server.join().expect("broker fixture panicked")
    }
}
