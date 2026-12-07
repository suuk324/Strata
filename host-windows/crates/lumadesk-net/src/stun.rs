//! RFC 5389 STUN Client, NAT Type Classifier, and Single-UDP Bidirectional Hole Puncher (V5 M5).
//! Shares the exact same `47990` UDP socket with media/control so NAT mappings match 1:1.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use rand::RngCore;
use tokio::net::UdpSocket;
use tracing::{debug, info};

use crate::discovery::collect_host_ip_inventory;
use crate::turn::canonical_socket_addr;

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

/// Disables Windows `WSAECONNRESET (10054)` on a shared UDP socket so an ICMP Port Unreachable
/// from one peer never crashes `recv_from` for active peers or STUN probes.
pub fn disable_udp_connreset(sock: &std::net::UdpSocket) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{WSAIoctl, SIO_UDP_CONNRESET, SOCKET};
        let raw = SOCKET(sock.as_raw_socket() as usize);
        let mut new_behavior: u32 = 0; // FALSE
        let mut bytes_returned: u32 = 0;
        let rc = WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            Some((&mut new_behavior as *mut u32).cast()),
            std::mem::size_of::<u32>() as u32,
            None,
            0,
            &mut bytes_returned,
            None,
            None,
        );
        if rc != 0 {
            debug!("WSAIoctl(SIO_UDP_CONNRESET=FALSE) returned {rc}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = sock;
}

/// Returns `true` only for globally routable public IPv4 destinations so LAN/loopback
/// datagrams (`127.0.0.1`, RFC1918, CGNAT/tailnet) stay on the OS loopback/LAN adapter
/// rather than being forced out the physical WAN NIC via `IP_UNICAST_IF`.
pub fn is_public_wan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xC0) == 64;
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || is_cgnat)
}

/// Resolves the interface index belonging to the local IPv4 address.
pub fn resolve_ipv4_if_index(local_ipv4: Ipv4Addr) -> Option<u32> {
    if local_ipv4.is_loopback() {
        return None;
    }
    if_addrs::get_if_addrs().ok()?.into_iter()
        .find(|interface| interface.ip() == IpAddr::V4(local_ipv4))?
        .index.filter(|index| *index != 0)
}

/// Sets `IP_UNICAST_IF` (in network byte order, `0` clears) directly on a Windows IPv4 UDP socket.
pub fn set_raw_udp_unicast_if_index(raw_socket: usize, if_idx: u32) -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, SOCKET};
        const IP_UNICAST_IF: i32 = 31;
        let sock = SOCKET(raw_socket);
        let be_idx = if_idx.to_be_bytes();
        setsockopt(sock, IPPROTO_IP.0, IP_UNICAST_IF, Some(&be_idx)) == 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (raw_socket, if_idx);
        false
    }
}

/// Applies or clears `IP_UNICAST_IF` (in network byte order) on a Windows IPv4 UDP socket
/// so outbound packets bypass active TUN/VPN default routes (`198.18.x.x` / `Wintun`).
pub fn pin_raw_udp_to_if(raw_socket: usize, local_ipv4: Option<Ipv4Addr>) -> Option<u32> {
    let Some(ip) = local_ipv4 else {
        set_raw_udp_unicast_if_index(raw_socket, 0);
        return None;
    };
    let idx = resolve_ipv4_if_index(ip)?;
    if set_raw_udp_unicast_if_index(raw_socket, idx) {
        Some(idx)
    } else {
        None
    }
}

/// Resolves the Windows physical interface index for `local_ipv4`
/// and applies `IP_UNICAST_IF` so outbound packets bypass active VPN/Clash TUN default routes!
pub fn pin_std_udp_to_physical_ipv4(sock: &std::net::UdpSocket, local_ipv4: Ipv4Addr) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawSocket;
        pin_raw_udp_to_if(sock.as_raw_socket() as usize, Some(local_ipv4)).is_some()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (sock, local_ipv4);
        false
    }
}

#[cfg(target_os = "windows")]
fn set_ipv6_unicast_interface(socket: &UdpSocket, index: u32) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKET,
    };
    // Winsock takes a host-order DWORD for IPv6, unlike IP_UNICAST_IF.
    let result = unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            IPPROTO_IPV6.0,
            IPV6_UNICAST_IF,
            Some(&index.to_ne_bytes()),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
    }
}

/// Tailscale-inspired Dual Independent UDP Socket (`v4: 0.0.0.0:port`, `v6: [::]:port` with `IPV6_V6ONLY = true`).
/// Splitting IPv4 and IPv6 allows `IP_UNICAST_IF` physical-NIC TUN bypass directly on the live `:47990`
/// IPv4 socket so STUN, punching, handshake, TURN, and video share the exact same live NAT mapping.
pub struct DualUdpSocket {
    pub v4: Arc<UdpSocket>,
    pub v6: Option<Arc<UdpSocket>>,
    bypass_v4_if: AtomicU32,
    applied_v4_if: Mutex<u32>,
    bypass_v6_if: AtomicU32,
    applied_v6_if: Mutex<u32>,
}

impl DualUdpSocket {
    pub fn bind(port: u16) -> Result<Arc<Self>> {
        let mk_std = |domain: socket2::Domain, addr: SocketAddr, only_v6: bool| -> Result<UdpSocket> {
            let sock = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
            if only_v6 {
                let _ = sock.set_only_v6(true);
            }
            let _ = sock.set_reuse_address(true);
            let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
            let _ = sock.set_recv_buffer_size(2 * 1024 * 1024);
            sock.bind(&addr.into())?;
            let std_udp: std::net::UdpSocket = sock.into();
            disable_udp_connreset(&std_udp);
            std_udp.set_nonblocking(true)?;
            Ok(UdpSocket::from_std(std_udp)?)
        };

        let v4 = Arc::new(mk_std(
            socket2::Domain::IPV4,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
            false,
        )?);
        let bound_port = v4.local_addr().map(|a| a.port()).unwrap_or(port);
        let v6 = mk_std(
            socket2::Domain::IPV6,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), bound_port),
            true,
        )
        .ok()
        .map(Arc::new);

        let dual = Arc::new(Self {
            v4,
            v6,
            bypass_v4_if: AtomicU32::new(0),
            applied_v4_if: Mutex::new(0),
            bypass_v6_if: AtomicU32::new(0),
            applied_v6_if: Mutex::new(0),
        });
        dual.apply_tun_bypass_if_needed();
        Ok(dual)
    }

    pub fn from_v4(v4: Arc<UdpSocket>) -> Arc<Self> {
        Arc::new(Self {
            v4,
            v6: None,
            bypass_v4_if: AtomicU32::new(0),
            applied_v4_if: Mutex::new(0),
            bypass_v6_if: AtomicU32::new(0),
            applied_v6_if: Mutex::new(0),
        })
    }

    pub fn local_port(&self) -> u16 {
        self.v4.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    pub fn pinned_if_index(&self) -> Option<u32> {
        let v = self.bypass_v4_if.load(Ordering::Relaxed);
        if v == 0 {
            None
        } else {
            Some(v)
        }
    }

    /// Inspects current NIC & TUN state and tracks the physical `if_index` used selectively for
    /// public WAN IPv4 destinations so LAN/loopback traffic never leaves the loopback/LAN stack.
    pub fn apply_tun_bypass_if_needed(&self) -> (bool, Option<u32>) {
        let inv = collect_host_ip_inventory();
        let target_ip = if inv.tun_proxy_detected {
            inv.lan_ipv4s.first().and_then(|s| s.parse::<Ipv4Addr>().ok())
        } else {
            None
        };
        let next_if = target_ip.and_then(resolve_ipv4_if_index);
        let next_val = next_if.unwrap_or(0);
        let prev_val = self.bypass_v4_if.swap(next_val, Ordering::Relaxed);

        if next_if.is_none() {
            let mut cur = self.applied_v4_if.lock().unwrap();
            if *cur != 0 {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::io::AsRawSocket;
                    set_raw_udp_unicast_if_index(self.v4.as_raw_socket() as usize, 0);
                }
                *cur = 0;
            }
        }

        if prev_val != next_val {
            match next_if {
                Some(idx) => info!(
                    "TUN proxy active -> pinned live UDP :{} IPv4 socket to physical NIC (if_index={idx}, lan={:?})",
                    self.local_port(),
                    target_ip
                ),
                None if prev_val != 0 => info!(
                    "TUN proxy cleared -> restored default IPv4 routing on UDP :{}",
                    self.local_port()
                ),
                None => {}
            }
        }
        let ipv6_bypass_if = inv.ipv6_bypass_if.filter(|_| inv.tun_proxy_detected && self.v6.is_some());
        let previous = self.bypass_v6_if.swap(ipv6_bypass_if.unwrap_or(0), Ordering::Relaxed);
        if previous != ipv6_bypass_if.unwrap_or(0) {
            info!(port = self.local_port(), ?ipv6_bypass_if, "Updated IPv6 UDP TUN bypass");
        }
        (inv.tun_proxy_detected, next_if)
    }

    fn try_send_v4_routed(&self, data: &[u8], dst: SocketAddr, dst_ip: Ipv4Addr) -> std::io::Result<usize> {
        let bypass = self.bypass_v4_if.load(Ordering::Relaxed);
        if bypass == 0 {
            return self.v4.try_send_to(data, dst);
        }
        let want = if is_public_wan_ipv4(dst_ip) { bypass } else { 0 };
        let mut cur = self.applied_v4_if.lock().unwrap();
        if *cur != want {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::io::AsRawSocket;
                set_raw_udp_unicast_if_index(self.v4.as_raw_socket() as usize, want);
            }
            *cur = want;
        }
        self.v4.try_send_to(data, dst)
    }

    fn try_send_v6_routed(&self, socket: &UdpSocket, data: &[u8], target: std::net::SocketAddrV6) -> std::io::Result<usize> {
        let mut applied = self.applied_v6_if.lock().unwrap();
        let wanted = if crate::discovery::is_global_ipv6(*target.ip()) {
            self.bypass_v6_if.load(Ordering::Relaxed)
        } else {
            0
        };
        if *applied != wanted {
            #[cfg(target_os = "windows")]
            set_ipv6_unicast_interface(socket, wanted)?;
            *applied = wanted;
        }
        socket.try_send_to(data, SocketAddr::V6(target))
    }

    pub async fn send_to(&self, data: &[u8], raw_target: SocketAddr) -> std::io::Result<usize> {
        let target = canonical_socket_addr(raw_target);
        match target {
            SocketAddr::V4(v4_dst) => {
                if self.bypass_v4_if.load(Ordering::Relaxed) == 0 {
                    return self.v4.send_to(data, target).await;
                }
                let dst_ip = *v4_dst.ip();
                loop {
                    match self.try_send_v4_routed(data, target, dst_ip) {
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            self.v4.writable().await?;
                        }
                        other => return other,
                    }
                }
            }
            SocketAddr::V6(dst) => {
                if let Some(ref v6) = self.v6 {
                    loop {
                        match self.try_send_v6_routed(v6, data, dst) {
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => v6.writable().await?,
                            result => return result,
                        }
                    }
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::AddrNotAvailable,
                        "IPv6 UDP socket unavailable",
                    ))
                }
            }
        }
    }

    pub fn try_send_to(&self, data: &[u8], raw_target: SocketAddr) -> std::io::Result<usize> {
        let target = canonical_socket_addr(raw_target);
        match target {
            SocketAddr::V4(v4_dst) => self.try_send_v4_routed(data, target, *v4_dst.ip()),
            SocketAddr::V6(dst) => {
                if let Some(ref v6) = self.v6 {
                    self.try_send_v6_routed(v6, data, dst)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::AddrNotAvailable,
                        "IPv6 UDP socket unavailable",
                    ))
                }
            }
        }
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

/// Sends RFC 5389 STUN Binding Requests concurrently on the host's live `47990` IPv4 socket
/// (with `active_txs` armed BEFORE each `send_to` so fast ~20ms replies are never missed).
pub async fn send_stun_probes_on_socket(
    sock: &DualUdpSocket,
    servers: &[String],
    active_txs: &Arc<Mutex<Vec<[u8; 12]>>>,
) {
    active_txs.lock().unwrap().clear();
    let mut set = tokio::task::JoinSet::new();
    for srv in servers.iter().take(6).cloned() {
        set.spawn_blocking(move || {
            srv.to_socket_addrs()
                .ok()
                .and_then(|mut it| it.find(|a| a.is_ipv4()))
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Some(addr)) = res {
            let (req, tx_id) = build_stun_binding_request();
            active_txs.lock().unwrap().push(tx_id);
            let _ = sock.send_to(&req, addr).await;
        }
    }
}

/// Fires simultaneous Single-UDP `PunchProbe (0x18)` bursts toward candidate peer endpoints
/// for 3.0 seconds (15 fast rounds @ 50ms + 15 sustained rounds @ 150ms), expanding ±1..±16
/// neighborhood ports plus 48 Tailscale-style Birthday-Paradox random ports when either side
/// sits behind Symmetric/Unknown NAT.
pub async fn send_udp_hole_punch_burst(sock: &DualUdpSocket, candidates: &[SocketAddr]) {
    send_udp_hole_punch_with_prediction(sock, candidates, false).await;
}

pub async fn send_udp_hole_punch_with_prediction(
    sock: &DualUdpSocket,
    candidates: &[SocketAddr],
    predict_neighborhood: bool,
) {
    let mut expanded: Vec<SocketAddr> = Vec::with_capacity(candidates.len() * 24 + 48);
    let mut seen = std::collections::HashSet::new();
    let mut push_unique = |addr: SocketAddr| {
        if seen.insert(addr) {
            expanded.push(addr);
        }
    };

    for &c in candidates {
        push_unique(c);
        if predict_neighborhood && c.is_ipv4() && c.port() > 1024 {
            for delta in 1..=16i32 {
                push_unique(SocketAddr::new(c.ip(), (c.port() as i32 + delta).clamp(1025, 65534) as u16));
                push_unique(SocketAddr::new(c.ip(), (c.port() as i32 - delta).clamp(1025, 65534) as u16));
            }
        }
    }

    if predict_neighborhood {
        if let Some(v4_cand) = candidates.iter().find(|c| c.is_ipv4()) {
            let mut rng_buf = [0u8; 96];
            rand::rngs::OsRng.fill_bytes(&mut rng_buf);
            for pair in rng_buf.chunks_exact(2) {
                let p = 1025u16 + (u16::from_le_bytes([pair[0], pair[1]]) % 64000);
                push_unique(SocketAddr::new(v4_cand.ip(), p));
            }
        }
    }

    for round in 0..30u64 {
        for &target in &expanded {
            let pkt = lumadesk_proto::media::build_plain_udp_packet(
                0,
                lumadesk_proto::media::UdpChannel::PunchProbe,
                round + 1,
                b"LD-PUNCH",
            );
            let _ = sock.send_to(&pkt, target).await;
        }
        let sleep_ms = if round < 15 { 50 } else { 150 };
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn winsock_ipv6_unicast_interface_uses_host_byte_order() -> Result<()> {
        use anyhow::Context;
        use windows::core::PSTR;
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{getsockopt, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKET};

        let index = if_addrs::get_if_addrs()?
            .iter()
            .find_map(|iface| (iface.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST)).then_some(iface.index).flatten())
            .context("IPv6 loopback interface missing")?;
        let socket = UdpSocket::bind("[::]:0").await?;
        for expected in [index, 0] {
            set_ipv6_unicast_interface(&socket, expected)?;
            let mut actual = [0; 4];
            let mut length = actual.len() as i32;
            let result = unsafe {
                getsockopt(
                    SOCKET(socket.as_raw_socket() as usize),
                    IPPROTO_IPV6.0,
                    IPV6_UNICAST_IF,
                    PSTR(actual.as_mut_ptr()),
                    &mut length,
                )
            };
            assert_eq!(result, 0);
            assert_eq!(length, 4);
            assert_eq!(u32::from_ne_bytes(actual), expected);
        }
        Ok(())
    }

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

    #[test]
    fn public_wan_ipv4_filter_excludes_loopback_lan_and_cgnat() {
        assert!(!is_public_wan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_public_wan_ipv4(Ipv4Addr::new(10, 100, 221, 43)));
        assert!(!is_public_wan_ipv4(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!is_public_wan_ipv4(Ipv4Addr::new(100, 64, 1, 1)));
        assert!(!is_public_wan_ipv4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(is_public_wan_ipv4(Ipv4Addr::new(117, 147, 88, 37)));
        assert!(is_public_wan_ipv4(Ipv4Addr::new(1, 1, 1, 1)));
    }
}
