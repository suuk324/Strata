//! Shared STUN Binding request and response wire format.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{anyhow, Result};
use rand::RngCore;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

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
pub fn parse_stun_binding_response(
    buf: &[u8],
    expected_tx_id: Option<&[u8; 12]>,
) -> Result<SocketAddr> {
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
