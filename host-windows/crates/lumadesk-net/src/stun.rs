//! RFC 5389 STUN Client, NAT Type Classifier, and Single-UDP Bidirectional Hole Puncher (V5 M5).
//! Shares the exact same `47990` UDP socket with media/control so NAT mappings match 1:1.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use anyhow::{anyhow, Result};
use rand::RngCore;
use tokio::net::UdpSocket;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NatType {
    ConeDirect,
    Symmetric,
    Unknown,
}

impl NatType {
    pub fn label(&self) -> &'static str {
        match self {
            Self::ConeDirect => "Cone NAT（支持单 UDP 双向打洞直连）",
            Self::Symmetric => "Symmetric NAT（对称型，建议优先使用公网 IPv6 或免费中继）",
            Self::Unknown => "单节点或受限探测（暂无法确认穿透能力）",
        }
    }
}

#[derive(Debug, Clone)]
pub struct StunProbeResult {
    pub mapped_addrs: Vec<SocketAddr>,
    pub nat_type: NatType,
}

/// Builds a 20-byte RFC 5389 STUN Binding Request with random 96-bit transaction ID.
pub fn build_stun_binding_request() -> ([u8; 20], [u8; 12]) {
    let mut tx_id = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut tx_id);
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(&tx_id);
    (pkt, tx_id)
}

/// Returns `true` if `buf` looks like an RFC 5389 STUN response (magic cookie at bytes 4..8).
#[inline]
pub fn is_stun_packet(buf: &[u8]) -> bool {
    buf.len() >= 20 && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) == STUN_MAGIC_COOKIE
}

/// Parses `XOR-MAPPED-ADDRESS` or `MAPPED-ADDRESS` from a STUN Binding Success Response.
pub fn parse_stun_binding_response(buf: &[u8], expected_tx_id: Option<&[u8; 12]>) -> Result<SocketAddr> {
    if !is_stun_packet(buf) {
        return Err(anyhow!("not a STUN packet"));
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    if msg_type != STUN_BINDING_SUCCESS {
        return Err(anyhow!("unexpected STUN message type 0x{msg_type:04x}"));
    }
    if let Some(exp) = expected_tx_id {
        if &buf[8..20] != exp {
            return Err(anyhow!("STUN transaction ID mismatch"));
        }
    }
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let end = (20 + msg_len).min(buf.len());
    let mut pos = 20usize;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &buf[pos..pos + attr_len];

        if attr_type == ATTR_XOR_MAPPED_ADDRESS && attr_len >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && attr_len >= 8 {
                let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
                return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport));
            } else if family == 0x02 && attr_len >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(&buf[8..20]);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ mask[i];
                }
                return Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == ATTR_MAPPED_ADDRESS && attr_len >= 8 {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]);
            if family == 0x01 {
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                return Ok(SocketAddr::new(IpAddr::V4(ip), port));
            }
        }

        // STUN attributes are padded to 4-byte boundaries
        let padded = (attr_len + 3) & !3;
        pos += padded;
    }

    Err(anyhow!("no MAPPED-ADDRESS attribute in STUN response"))
}

/// Classifies Cone vs Symmetric NAT from multiple STUN responses received on the same local port.
/// Requires >= 2 STUN servers returning the exact same public port; a single reply stays `Unknown`
/// so proxy/packet-loss environments never trigger a false green "ConeDirect" light!
pub fn classify_nat(mapped: &[SocketAddr]) -> NatType {
    if mapped.len() < 2 {
        return NatType::Unknown;
    }
    let first_port = mapped[0].port();
    if mapped.iter().all(|a| a.port() == first_port) {
        NatType::ConeDirect
    } else {
        NatType::Symmetric
    }
}

/// Resolves the Windows physical interface index for `local_ipv4` via `GetBestInterface`
/// and applies `IP_UNICAST_IF` so outbound packets bypass active VPN/Clash TUN default routes!
pub fn pin_std_udp_to_physical_ipv4(sock: &std::net::UdpSocket, local_ipv4: Ipv4Addr) -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::NetworkManagement::IpHelper::GetBestInterface;
        use windows::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, SOCKET};

        const IP_UNICAST_IF: i32 = 31;
        let dest_ip = u32::from_ne_bytes(local_ipv4.octets());
        let mut if_idx = 0u32;
        if GetBestInterface(dest_ip, &mut if_idx) == 0 && if_idx != 0 {
            let be_idx = if_idx.to_be_bytes();
            let raw = SOCKET(sock.as_raw_socket() as usize);
            return setsockopt(raw, IPPROTO_IP.0, IP_UNICAST_IF, Some(&be_idx)) == 0;
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (sock, local_ipv4);
        false
    }
}

/// Runs a TUN-bypassed STUN probe bound directly to the primary physical LAN IPv4 adapter
/// using `IP_UNICAST_IF`, preventing Clash/Mihomo/Xxyun 198.18.x.x TUN hijacking!
pub async fn probe_stun_bypassing_tun(servers: &[String], lan_ipv4: Ipv4Addr) -> StunProbeResult {
    let std_sock = match std::net::UdpSocket::bind((lan_ipv4, 0)) {
        Ok(s) => s,
        Err(_) => return probe_stun_servers(servers).await,
    };
    let pinned = pin_std_udp_to_physical_ipv4(&std_sock, lan_ipv4);
    let _ = std_sock.set_nonblocking(true);
    let Ok(sock) = UdpSocket::from_std(std_sock) else {
        return StunProbeResult {
            mapped_addrs: Vec::new(),
            nat_type: NatType::Unknown,
        };
    };

    let mut tx_ids = Vec::new();
    for srv in servers.iter().take(5) {
        let srv_c = srv.clone();
        if let Ok(Ok(addrs)) =
            tokio::task::spawn_blocking(move || srv_c.to_socket_addrs().map(|it| it.collect::<Vec<_>>())).await
        {
            if let Some(addr) = addrs.into_iter().find(|a| a.is_ipv4()) {
                let (req, tx_id) = build_stun_binding_request();
                tx_ids.push(tx_id);
                let _ = sock.send_to(&req, addr).await;
            }
        }
    }

    let mut mapped = Vec::new();
    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1400);
    while tokio::time::Instant::now() < deadline && mapped.len() < 3 {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remain, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _))) => {
                if let Some(tx) = tx_ids
                    .iter()
                    .find(|t| parse_stun_binding_response(&buf[..n], Some(t)).is_ok())
                {
                    if let Ok(addr) = parse_stun_binding_response(&buf[..n], Some(tx)) {
                        mapped.push(addr);
                    }
                }
            }
            _ => break,
        }
    }
    let nat_type = classify_nat(&mapped);
    tracing::debug!(
        "Physical-NIC STUN probe (lan={}, ip_unicast_if={}): replies={}, nat={:?}",
        lan_ipv4,
        pinned,
        mapped.len(),
        nat_type
    );
    StunProbeResult {
        mapped_addrs: mapped,
        nat_type,
    }
}

/// Standalone STUN probe using an ephemeral UDP socket (for UI network health diagnostics).
pub async fn probe_stun_servers(servers: &[String]) -> StunProbeResult {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        return StunProbeResult {
            mapped_addrs: Vec::new(),
            nat_type: NatType::Unknown,
        };
    };

    let mut tx_ids = Vec::new();
    for srv in servers.iter().take(5) {
        if let Ok(mut addrs) = srv.to_socket_addrs() {
            if let Some(addr) = addrs.find(|a| a.is_ipv4()) {
                let (req, tx_id) = build_stun_binding_request();
                tx_ids.push(tx_id);
                let _ = sock.send_to(&req, addr).await;
            }
        }
    }

    let mut mapped = Vec::new();
    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    while tokio::time::Instant::now() < deadline && mapped.len() < 3 {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remain, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _))) => {
                if let Some(tx) = tx_ids
                    .iter()
                    .find(|t| parse_stun_binding_response(&buf[..n], Some(t)).is_ok())
                {
                    if let Ok(addr) = parse_stun_binding_response(&buf[..n], Some(tx)) {
                        mapped.push(addr);
                    }
                }
            }
            _ => break,
        }
    }

    let nat_type = classify_nat(&mapped);
    StunProbeResult {
        mapped_addrs: mapped,
        nat_type,
    }
}

/// Sends RFC 5389 STUN Binding Requests directly on the host's shared `47990` UDP socket
/// so the discovered public IP:Port matches the live NAT mapping 1:1.
/// Returns the generated 12-byte Transaction IDs so callers can strictly validate incoming responses.
pub async fn send_stun_probes_on_socket(sock: &UdpSocket, servers: &[String]) -> Vec<[u8; 12]> {
    let local_is_v6 = sock.local_addr().map(|a| a.is_ipv6()).unwrap_or(false);
    let mut tx_ids = Vec::new();
    for srv in servers.iter().take(5) {
        let srv_clone = srv.clone();
        if let Ok(Ok(addrs)) =
            tokio::task::spawn_blocking(move || srv_clone.to_socket_addrs().map(|it| it.collect::<Vec<_>>())).await
        {
            if let Some(addr) = addrs.into_iter().find(|a| a.is_ipv4()) {
                let target = if local_is_v6 {
                    match addr {
                        SocketAddr::V4(v4) => {
                            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
                        }
                        other => other,
                    }
                } else {
                    addr
                };
                let (req, tx_id) = build_stun_binding_request();
                tx_ids.push(tx_id);
                let _ = sock.send_to(&req, target).await;
            }
        }
    }
    tx_ids
}

/// Fires simultaneous Single-UDP `PunchProbe (0x18)` bursts toward candidate peer endpoints
/// (plus ±1..±6 neighborhood ports when `predict_neighborhood` is true for Symmetric NAT)
/// to open stateful IPv6 firewalls and IPv4 NAT mappings in <150ms.
pub async fn send_udp_hole_punch_burst(sock: &UdpSocket, candidates: &[SocketAddr]) {
    send_udp_hole_punch_with_prediction(sock, candidates, false).await;
}

pub async fn send_udp_hole_punch_with_prediction(
    sock: &UdpSocket,
    candidates: &[SocketAddr],
    predict_neighborhood: bool,
) {
    let local_is_v6 = sock.local_addr().map(|a| a.is_ipv6()).unwrap_or(false);
    let mut expanded: Vec<SocketAddr> = Vec::with_capacity(candidates.len() * 8);
    for &c in candidates {
        expanded.push(c);
        if predict_neighborhood && c.is_ipv4() && c.port() > 1024 {
            for delta in [-4i32, -3, -2, -1, 1, 2, 3, 4, 5, 6] {
                let p = (c.port() as i32 + delta).clamp(1025, 65534) as u16;
                expanded.push(SocketAddr::new(c.ip(), p));
            }
        }
    }
    for round in 0..5u64 {
        for &raw_target in &expanded {
            let target = if local_is_v6 {
                match raw_target {
                    SocketAddr::V4(v4) => {
                        SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
                    }
                    other => other,
                }
            } else {
                raw_target
            };
            let pkt = lumadesk_proto::media::build_plain_udp_packet(
                0,
                lumadesk_proto::media::UdpChannel::PunchProbe,
                round + 1,
                b"LD-PUNCH",
            );
            let _ = sock.send_to(&pkt, target).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_xor_mapped_ipv4_and_nat_classifier() {
        let (req, tx_id) = build_stun_binding_request();
        assert_eq!(req.len(), 20);
        assert!(is_stun_packet(&req));

        // Craft valid RFC 5389 Binding Success with XOR-MAPPED-ADDRESS 203.0.113.5:47990
        let mut resp = vec![0u8; 32];
        resp[0..2].copy_from_slice(&STUN_BINDING_SUCCESS.to_be_bytes());
        resp[2..4].copy_from_slice(&12u16.to_be_bytes());
        resp[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        resp[8..20].copy_from_slice(&tx_id);
        resp[20..22].copy_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        resp[22..24].copy_from_slice(&8u16.to_be_bytes());
        resp[24] = 0;
        resp[25] = 0x01; // IPv4
        let xport = 47990u16 ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        resp[26..28].copy_from_slice(&xport.to_be_bytes());
        let xip = u32::from(Ipv4Addr::new(203, 0, 113, 5)) ^ STUN_MAGIC_COOKIE;
        resp[28..32].copy_from_slice(&xip.to_be_bytes());

        let parsed = parse_stun_binding_response(&resp, Some(&tx_id)).unwrap();
        assert_eq!(parsed, "203.0.113.5:47990".parse::<SocketAddr>().unwrap());

        assert_eq!(
            classify_nat(&[
                "203.0.113.5:47990".parse().unwrap(),
                "203.0.113.5:47990".parse().unwrap()
            ]),
            NatType::ConeDirect
        );
        assert_eq!(
            classify_nat(&[
                "203.0.113.5:47990".parse().unwrap(),
                "203.0.113.5:51234".parse().unwrap()
            ]),
            NatType::Symmetric
        );
    }
}
