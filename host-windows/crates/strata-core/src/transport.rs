use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{ensure, Result};
use tokio::net::UdpSocket;

use crate::rtc::{Candidate, Peer};

/// Holds each address family's socket for the lifetime of the transport.
/// The embedding process owns interface selection and socket options.
pub struct UdpSockets {
    v4: Option<Arc<UdpSocket>>,
    v6: Option<Arc<UdpSocket>>,
}

impl UdpSockets {
    pub fn new(v4: Option<Arc<UdpSocket>>, v6: Option<Arc<UdpSocket>>) -> Result<Self> {
        ensure!(v4.is_some() || v6.is_some(), "no UDP socket");
        if let Some(socket) = &v4 {
            ensure!(socket.local_addr()?.is_ipv4(), "expected IPv4 socket");
        }
        if let Some(socket) = &v6 {
            ensure!(socket.local_addr()?.is_ipv6(), "expected IPv6 socket");
        }
        Ok(Self { v4, v6 })
    }

    pub fn socket(&self, addr: SocketAddr) -> Option<&UdpSocket> {
        if addr.is_ipv4() {
            self.v4.as_deref()
        } else {
            self.v6.as_deref()
        }
    }

    pub fn endpoint(&self, ip: IpAddr) -> Result<SocketAddr> {
        let addr = SocketAddr::new(ip, 0);
        let Some(socket) = self.socket(addr) else {
            anyhow::bail!("address family unavailable")
        };
        Ok(SocketAddr::new(ip, socket.local_addr()?.port()))
    }

    pub fn host(&self, ip: IpAddr) -> Result<Candidate> {
        Ok(Candidate::host(self.endpoint(ip)?, "udp")?)
    }

    pub fn reflexive(&self, ip: IpAddr, mapped: SocketAddr) -> Result<Candidate> {
        Ok(Candidate::server_reflexive(
            mapped,
            self.endpoint(ip)?,
            "udp",
        )?)
    }

    pub fn relayed(&self, ip: IpAddr, allocation: SocketAddr) -> Result<Candidate> {
        // From ICE's perspective the allocation relays UDP. The connection to
        // the TURN server can still run over a TLS stream.
        Ok(Candidate::relayed(allocation, self.endpoint(ip)?, "udp")?)
    }
}

/// Pass TURN Data-Indications or ChannelData to ICE with the relayed address
/// as the destination, leaving the application transport to unwrap the frame.
pub fn receive_relay(
    peer: &mut Peer,
    now: Instant,
    from: SocketAddr,
    relay: SocketAddr,
    data: &[u8],
) -> Result<bool> {
    peer.receive(now, from, relay, data)
}
