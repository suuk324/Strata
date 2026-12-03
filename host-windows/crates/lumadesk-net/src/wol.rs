//! Wake-on-LAN (WOL) Magic Packet sender (V5 M6).

use std::net::{Ipv4Addr, UdpSocket};

use anyhow::{anyhow, Result};

/// Parses a MAC address like `"AA:BB:CC:DD:EE:FF"` or `"AA-BB-CC-DD-EE-FF"` into 6 bytes.
pub fn parse_mac(mac_str: &str) -> Result<[u8; 6]> {
    let cleaned: String = mac_str
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if cleaned.len() != 12 {
        return Err(anyhow!("invalid MAC address: {mac_str}"));
    }
    let bytes = hex::decode(&cleaned)?;
    let mut out = [0u8; 6];
    out.copy_from_slice(&bytes[..6]);
    Ok(out)
}

/// Builds a 102-byte IEEE Wake-on-LAN Magic Packet (`6 × 0xFF` + `16 × MAC`).
pub fn build_wol_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[0..6].fill(0xFF);
    for i in 0..16 {
        pkt[6 + i * 6..12 + i * 6].copy_from_slice(&mac);
    }
    pkt
}

/// Broadcasts a Wake-on-LAN Magic Packet on UDP port 9.
pub fn send_wol_packet(mac_str: &str) -> Result<()> {
    let mac = parse_mac(mac_str)?;
    let pkt = build_wol_magic_packet(mac);
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_broadcast(true)?;
    sock.send_to(&pkt, (Ipv4Addr::BROADCAST, 9))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wol_magic_packet_is_102_bytes() {
        let mac = parse_mac("AA:BB:CC:11:22:33").unwrap();
        let pkt = build_wol_magic_packet(mac);
        assert_eq!(&pkt[0..6], &[0xFF; 6]);
        assert_eq!(&pkt[6..12], &[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
        assert_eq!(&pkt[96..102], &[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
    }
}
