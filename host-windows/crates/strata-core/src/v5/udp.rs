use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    sync::Arc,
};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use super::signal::Candidates;

const MIB: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct BufferSizes {
    pub receive_requested: usize,
    pub receive_actual: usize,
    pub send_actual: usize,
}

#[derive(Clone, Debug)]
pub struct InterfaceAddress {
    pub name: String,
    pub ip: IpAddr,
    pub index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct NetworkInventory {
    pub local: Vec<InterfaceAddress>,
    pub tun_proxy: bool,
    pub physical_v4: Option<u32>,
    pub physical_v6: Option<u32>,
}

fn proxy(name: &str, ip: IpAddr) -> bool {
    ["meta", "clash", "mihomo", "wintun", "sing-box", "utun"]
        .iter()
        .any(|word| name.contains(word))
        || matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [198, 18 | 19, ..]))
}

fn mesh(name: &str, ip: IpAddr) -> bool {
    [
        "tailscale",
        "easytier",
        "zerotier",
        "wireguard",
        "wg0",
        "wg-",
    ]
    .iter()
    .any(|word| name.contains(word))
        || matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [100, 64..=127, ..]))
}

pub(crate) fn global_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xe000) == 0x2000 && ip.segments()[..2] != [0x2001, 0x0db8]
}

impl NetworkInventory {
    pub fn candidates(&self, port: u16) -> Candidates {
        let mut candidates = Candidates::default();
        for interface in &self.local {
            let ip = interface.ip;
            let name = interface.name.to_lowercase();
            if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
                continue;
            }
            if mesh(&name, ip) {
                let addr = match ip {
                    IpAddr::V6(ip) if ip.is_unicast_link_local() => continue,
                    _ => SocketAddr::new(ip, port),
                };
                candidates.mesh_ips.push(addr);
                continue;
            }
            if matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [192, 0, 0, _]))
                || proxy(&name, ip)
            {
                continue;
            }
            match ip {
                IpAddr::V4(ip) => {
                    let addr = std::net::SocketAddrV4::new(ip, port);
                    if matches!(ip.octets(), [172, 20, 10, _] | [192, 168, 42, _])
                        || ["usb", "rndis", "iphone", "ipheth"]
                            .iter()
                            .any(|word| name.contains(word))
                    {
                        candidates.usb_v4.push(addr);
                    } else {
                        candidates.lan_v4.push(addr);
                    }
                }
                IpAddr::V6(ip) if global_v6(ip) => {
                    candidates.global_v6.push(SocketAddrV6::new(ip, port, 0, 0));
                }
                _ => {}
            }
        }
        candidates
    }
}

pub fn collect_v5_network_inventory() -> io::Result<NetworkInventory> {
    #[allow(unused_mut)]
    let mut inventory = NetworkInventory {
        local: if_addrs::get_if_addrs()?
            .into_iter()
            .map(|interface| {
                let ip = interface.ip();
                #[cfg(windows)]
                let name = win::interface_name(interface.index).unwrap_or(interface.name);
                #[cfg(not(windows))]
                let name = interface.name;
                InterfaceAddress {
                    name,
                    ip,
                    index: interface.index,
                }
            })
            .collect(),
        ..NetworkInventory::default()
    };
    inventory.tun_proxy = inventory.local.iter().any(|entry| {
        let name = entry.name.to_lowercase();
        proxy(&name, entry.ip) && !mesh(&name, entry.ip)
    });
    #[cfg(windows)]
    if inventory.tun_proxy {
        inventory.physical_v4 = win::physical_default(&inventory, false);
        inventory.physical_v6 = win::physical_default(&inventory, true);
    }
    Ok(inventory)
}

pub(crate) fn bind_socket(addr: SocketAddr) -> io::Result<(Arc<UdpSocket>, BufferSizes)> {
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.bind(&addr.into())?;
    let mut receive_requested = 0;
    let mut receive_actual = 0;
    // Some kernels clamp a successful setsockopt to the system maximum.
    for requested in [4 * MIB, 2 * MIB, MIB] {
        if socket.set_recv_buffer_size(requested).is_ok() {
            let actual = socket.recv_buffer_size()?;
            receive_requested = requested;
            receive_actual = actual;
            if actual >= requested {
                break;
            }
        }
    }
    if receive_requested == 0 {
        return Err(io::Error::other("could not configure UDP receive buffer"));
    }
    if ![2 * MIB, MIB, 512 * 1024]
        .into_iter()
        .any(|requested| socket.set_send_buffer_size(requested).is_ok())
    {
        return Err(io::Error::other("could not configure UDP send buffer"));
    }
    let send_actual = socket.send_buffer_size()?;
    socket.set_nonblocking(true)?;
    let socket: std::net::UdpSocket = socket.into();
    #[cfg(windows)]
    win::disable_udp_connreset(&socket)?;
    let socket = UdpSocket::from_std(socket)?;
    Ok((
        Arc::new(socket),
        BufferSizes {
            receive_requested,
            receive_actual,
            send_actual,
        },
    ))
}

struct Lane {
    socket: Arc<UdpSocket>,
    buffers: BufferSizes,
    #[cfg(windows)]
    routing: std::sync::Mutex<u32>,
    #[cfg(windows)]
    physical: Option<u32>,
}

impl Lane {
    fn bind(address: SocketAddr, _physical: Option<u32>) -> io::Result<Self> {
        let (socket, buffers) = bind_socket(address)?;
        Ok(Self {
            socket,
            buffers,
            #[cfg(windows)]
            routing: std::sync::Mutex::new(0),
            #[cfg(windows)]
            physical: _physical,
        })
    }

    async fn send(&self, bytes: &[u8], peer: SocketAddr, _use_physical: bool) -> io::Result<usize> {
        #[cfg(windows)]
        if let Some(physical) = self.physical {
            let wanted = if _use_physical { physical } else { 0 };
            loop {
                self.socket.writable().await?;
                // Change the socket-wide option and issue sendto in the same critical section.
                let mut applied = self.routing.lock().expect("UDP route lock poisoned");
                if *applied != wanted {
                    win::pin(&self.socket, peer.is_ipv6(), wanted)?;
                    *applied = wanted;
                }
                match self.socket.try_send_to(bytes, peer) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    sent => return sent,
                }
            }
        }
        self.socket.send_to(bytes, peer).await
    }
}

pub(crate) fn bind_physical_udp(addr: SocketAddr, _peer: SocketAddr) -> io::Result<Arc<UdpSocket>> {
    let (socket, _) = bind_socket(addr)?;
    #[cfg(windows)]
    if !super::relay::is_lan_socket_addr(_peer) && !super::relay::is_mesh_socket_addr(_peer) {
        let inventory = collect_v5_network_inventory()?;
        let index = if addr.is_ipv6() { inventory.physical_v6 } else { inventory.physical_v4 };
        if let Some(index) = index {
            win::pin(&socket, addr.is_ipv6(), index)?;
        }
    }
    Ok(socket)
}

pub struct DualUdp {
    v4: Lane,
    v6: Option<Lane>,
    inventory: NetworkInventory,
}

impl DualUdp {
    pub fn bind(port: u16) -> io::Result<Self> {
        Self::bind_with_inventory(port, collect_v5_network_inventory()?)
    }

    pub fn bind_with_inventory(port: u16, mut inventory: NetworkInventory) -> io::Result<Self> {
        let v4 = Lane::bind((Ipv4Addr::UNSPECIFIED, port).into(), inventory.physical_v4)?;
        let port = v4.socket.local_addr()?.port();
        let v6 = Lane::bind((Ipv6Addr::UNSPECIFIED, port).into(), inventory.physical_v6).ok();
        if v6.is_none() {
            inventory.local.retain(|entry| entry.ip.is_ipv4());
        }
        Ok(Self { v4, v6, inventory })
    }

    pub fn local_port(&self) -> io::Result<u16> {
        self.v4.socket.local_addr().map(|addr| addr.port())
    }

    pub fn buffers(&self) -> (BufferSizes, BufferSizes) {
        (self.v4.buffers, self.v6.as_ref().map_or(BufferSizes::default(), |lane| lane.buffers))
    }

    pub fn inventory(&self) -> &NetworkInventory {
        &self.inventory
    }

    pub fn socket(&self, v6: bool) -> Arc<UdpSocket> {
        Arc::clone(&self.lane(v6).unwrap_or(&self.v4).socket)
    }

    pub(crate) fn bind_wan_v4(&self) -> io::Result<Arc<UdpSocket>> {
        let (socket, _) = bind_socket((Ipv4Addr::UNSPECIFIED, 0).into())?;
        #[cfg(windows)]
        if let Some(index) = self.inventory.physical_v4 {
            win::pin(&socket, false, index)?;
        }
        Ok(socket)
    }

    fn lane(&self, v6: bool) -> Option<&Lane> {
        if v6 { self.v6.as_ref() } else { Some(&self.v4) }
    }

    pub async fn send_to(&self, bytes: &[u8], peer: SocketAddr) -> io::Result<usize> {
        let use_physical = match peer.ip() {
            IpAddr::V4(ip) => {
                !(ip.is_private()
                    || ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_multicast()
                    || ip.is_broadcast()
                    || ip.is_unspecified()
                    || matches!(ip.octets(), [100, 64..=127, ..] | [192, 0, 0, ..]))
            }
            IpAddr::V6(ip) => global_v6(ip),
        };
        self.send_routed(bytes, peer, use_physical).await
    }

    /// LAN and mesh routes pass false even when the peer uses public-looking address space.
    pub(crate) async fn send_routed(
        &self,
        bytes: &[u8],
        peer: SocketAddr,
        physical: bool,
    ) -> io::Result<usize> {
        self.lane(peer.is_ipv6())
            .ok_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "IPv6 UDP unavailable"))?
            .send(bytes, peer, physical).await
    }

    pub async fn recv_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let Some(v6) = &self.v6 else {
            return self.v4.socket.recv_from(buffer).await;
        };
        // Wait for readiness first so both branches never borrow the same output buffer.
        loop {
            let lane = tokio::select! {
                result = self.v4.socket.readable() => { result?; &self.v4 },
                result = v6.socket.readable() => { result?; v6 },
            };
            match lane.socket.try_recv_from(buffer) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::{
        NetworkManagement::IpHelper::{
            FreeMibTable, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry, MIB_IF_ROW2,
            MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW,
        },
        Networking::WinSock::{
            setsockopt, WSAGetLastError, WSAIoctl, AF_INET, AF_INET6, IPPROTO_IP, IPPROTO_IPV6,
            IPV6_UNICAST_IF, SIO_UDP_CONNRESET, SOCKET,
        },
    };

    pub(super) fn disable_udp_connreset(socket: &std::net::UdpSocket) -> io::Result<()> {
        let enabled: u32 = 0;
        let mut returned = 0;
        // The socket is live and the stack-owned input remains valid for this synchronous call.
        let result = unsafe {
            WSAIoctl(
                SOCKET(socket.as_raw_socket() as usize),
                SIO_UDP_CONNRESET,
                Some((&enabled as *const u32).cast()),
                std::mem::size_of_val(&enabled) as u32,
                None,
                0,
                &mut returned,
                None,
                None,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
        }
    }

    pub(super) fn interface_name(index: Option<u32>) -> Option<String> {
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index?,
            ..Default::default()
        };
        // The Windows API fills a caller-owned, initialized row.
        if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
            return None;
        }
        let decode = |value: &[u16]| {
            String::from_utf16_lossy(value.split(|&c| c == 0).next().unwrap_or_default())
        };
        Some(format!(
            "{} {}",
            decode(&row.Alias),
            decode(&row.Description)
        ))
    }

    pub(super) fn physical_default(inventory: &NetworkInventory, v6: bool) -> Option<u32> {
        let family = if v6 { AF_INET6 } else { AF_INET };
        let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        // Windows allocates this variable-length table and provides its entry count.
        if unsafe { GetIpForwardTable2(family, &mut table) }.0 != 0 || table.is_null() {
            return None;
        }
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        let best = rows
            .iter()
            .filter_map(|row| {
                if row.DestinationPrefix.PrefixLength != 0 {
                    return None;
                }
                let index = row.InterfaceIndex;
                let mut nic = MIB_IF_ROW2 {
                    InterfaceIndex: index,
                    ..Default::default()
                };
                // IANA Ethernet, Wi-Fi, USB tether (Ethernet), and mobile broadband.
                if unsafe { GetIfEntry2(&mut nic) }.0 != 0
                    || !matches!(nic.Type, 6 | 71 | 243 | 244)
                {
                    return None;
                }
                let usable = inventory.local.iter().any(|entry| {
                    if entry.index != Some(index)
                        || entry.ip.is_ipv6() != v6
                        || entry.ip.is_loopback()
                    {
                        return false;
                    }
                    let name = entry.name.to_lowercase();
                    !proxy(&name, entry.ip) && !mesh(&name, entry.ip)
                });
                if !usable {
                    return None;
                }
                let mut ip = MIB_IPINTERFACE_ROW {
                    Family: family,
                    InterfaceIndex: index,
                    ..Default::default()
                };
                (unsafe { GetIpInterfaceEntry(&mut ip) }.0 == 0)
                    .then_some((row.Metric.saturating_add(ip.Metric), index))
            })
            .min()
            .map(|(_, index)| index);
        unsafe { FreeMibTable(table.cast()) };
        best
    }

    pub(super) fn pin(socket: &UdpSocket, v6: bool, index: u32) -> io::Result<()> {
        let (level, option, bytes) = if v6 {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, index.to_ne_bytes())
        } else {
            (IPPROTO_IP, 31, index.to_be_bytes())
        };
        if unsafe {
            setsockopt(
                SOCKET(socket.as_raw_socket() as usize),
                level.0,
                option,
                Some(&bytes),
            )
        } == 0
        {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
        }
    }
}
