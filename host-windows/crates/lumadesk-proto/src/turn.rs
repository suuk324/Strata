//! Portable TURN wire encoding shared by the Windows host and Rust controllers.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use anyhow::{anyhow, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
pub const STUN_MAGIC_BYTES: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];

// RFC 5766 TURN Message Types
pub const MSG_ALLOCATE_REQ: u16 = 0x0003;
pub const MSG_ALLOCATE_OK: u16 = 0x0103;
pub const MSG_ALLOCATE_ERR: u16 = 0x0113;

pub const MSG_REFRESH_REQ: u16 = 0x0004;
pub const MSG_REFRESH_OK: u16 = 0x0104;
pub const MSG_REFRESH_ERR: u16 = 0x0114;

pub const MSG_CREATE_PERM_REQ: u16 = 0x0008;
pub const MSG_CREATE_PERM_OK: u16 = 0x0108;
pub const MSG_CREATE_PERM_ERR: u16 = 0x0118;

pub const MSG_CHANNEL_BIND_REQ: u16 = 0x0009;
pub const MSG_CHANNEL_BIND_OK: u16 = 0x0109;
pub const MSG_CHANNEL_BIND_ERR: u16 = 0x0119;

pub const MSG_SEND_IND: u16 = 0x0016;
pub const MSG_DATA_IND: u16 = 0x0017;

// STUN / TURN Attribute Types
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;

// ---------------------------------------------------------------------------
// Minimal Pure-Rust RFC 1321 MD5 + RFC 3174 SHA-1 + RFC 2104 HMAC-SHA1
// (Required solely by RFC 5389 / 5766 TURN long-term credential auth)
// ---------------------------------------------------------------------------

pub fn md5_digest(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        k_block[..20].copy_from_slice(&sha1_digest(key));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    for b in k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    for b in k_block {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

/// Computes RFC 5389 long-term credential key `MD5(username ":" realm ":" password)`.
pub fn compute_turn_ha1(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let s = format!("{username}:{realm}:{password}");
    md5_digest(s.as_bytes())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnIceCredentials {
    pub turn_url: String,
    pub username: String,
    pub credential: String,
}

/// Returns `true` only for globally routable unicast IPv4 addresses that public TURN relays (e.g. Cloudflare) can forward.
pub fn is_turn_relayable_ip(ip: IpAddr) -> bool {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4,
            None => return false,
        },
    };
    let oct = v4.octets();
    !v4.is_private()
        && !v4.is_loopback()
        && !v4.is_link_local()
        && !v4.is_unspecified()
        && !v4.is_broadcast()
        && !v4.is_multicast()
        && oct[0] != 0
        && oct[0] < 240
        && !(oct[0] == 100 && (64..=127).contains(&oct[1]))
        && !(oct[0] == 192 && oct[1] == 0 && oct[2] == 0)
        && !(oct[0] == 198 && (oct[1] == 18 || oct[1] == 19))
}

/// Parses `turn:host:port?transport=udp` or `host:port` into `(host, port)`.
pub fn parse_turn_udp_host_port(url: &str) -> Result<(String, u16)> {
    let trimmed = url.trim();
    let stripped = trimmed
        .strip_prefix("turns:")
        .or_else(|| trimmed.strip_prefix("turn:"))
        .unwrap_or(trimmed);
    let before_query = stripped.split('?').next().unwrap_or(stripped).trim();
    if before_query.is_empty() {
        return Err(anyhow!("TURN 服务器地址为空"));
    }
    // IPv6 `[addr]:port`
    if let Some(rest) = before_query.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(3478);
            return Ok((host.to_string(), port));
        }
    }
    if let Some((host, port_str)) = before_query.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return Ok((host.to_string(), port));
        }
    }
    Ok((before_query.to_string(), 3478))
}

/// Resolves a TURN host:port into an IPv4/IPv6 `SocketAddr` (preferring IPv4 for widest UDP relay reach).
pub fn resolve_turn_server_addr(turn_url: &str) -> Result<SocketAddr> {
    let (host, port) = parse_turn_udp_host_port(turn_url)?;
    let addrs: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .with_context(|| format!("无法解析 TURN 域名 {host}:{port}"))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| anyhow!("TURN 域名未返回有效 IP: {host}:{port}"))
}

// ---------------------------------------------------------------------------
// RFC 5766 Wire Packet Builders & Parsers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TurnAuthContext<'a> {
    pub username: &'a str,
    pub realm: &'a str,
    pub nonce: &'a str,
    pub ha1_key: &'a [u8; 16],
}

pub fn new_tx_id() -> [u8; 12] {
    let mut tx = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut tx);
    tx
}

fn push_attr(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    for _ in 0..pad {
        buf.push(0);
    }
}

fn encode_xor_addr(addr: SocketAddr, tx_id: &[u8; 12]) -> Vec<u8> {
    let mut val = Vec::with_capacity(20);
    val.push(0x00);
    let xport = addr.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    match addr.ip() {
        IpAddr::V4(v4) => {
            val.push(0x01);
            val.extend_from_slice(&xport.to_be_bytes());
            let oct = v4.octets();
            for i in 0..4 {
                val.push(oct[i] ^ STUN_MAGIC_BYTES[i]);
            }
        }
        IpAddr::V6(v6) => {
            val.push(0x02);
            val.extend_from_slice(&xport.to_be_bytes());
            let oct = v6.octets();
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_BYTES);
            mask[4..16].copy_from_slice(tx_id);
            for i in 0..16 {
                val.push(oct[i] ^ mask[i]);
            }
        }
    }
    val
}

fn decode_xor_addr(val: &[u8], tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if val.len() < 8 {
        return None;
    }
    let family = val[1];
    let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    match family {
        0x01 => {
            let ip = Ipv4Addr::new(
                val[4] ^ STUN_MAGIC_BYTES[0],
                val[5] ^ STUN_MAGIC_BYTES[1],
                val[6] ^ STUN_MAGIC_BYTES[2],
                val[7] ^ STUN_MAGIC_BYTES[3],
            );
            Some(SocketAddr::new(IpAddr::V4(ip), xport))
        }
        0x02 if val.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_BYTES);
            mask[4..16].copy_from_slice(tx_id);
            let mut oct = [0u8; 16];
            for i in 0..16 {
                oct[i] = val[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(oct)), xport))
        }
        _ => None,
    }
}

fn finalize_stun_turn_packet(
    msg_type: u16,
    tx_id: &[u8; 12],
    attrs: &[u8],
    auth: Option<&TurnAuthContext<'_>>,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(20 + attrs.len() + 128);
    pkt.extend_from_slice(&msg_type.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes()); // placeholder length
    pkt.extend_from_slice(&STUN_MAGIC_BYTES);
    pkt.extend_from_slice(tx_id);
    pkt.extend_from_slice(attrs);

    if let Some(a) = auth {
        push_attr(&mut pkt, ATTR_USERNAME, a.username.as_bytes());
        push_attr(&mut pkt, ATTR_REALM, a.realm.as_bytes());
        push_attr(&mut pkt, ATTR_NONCE, a.nonce.as_bytes());

        // Per RFC 5389 §15.4: length field includes the 24-byte MESSAGE-INTEGRITY attribute itself
        let len_with_mi = (pkt.len() - 20 + 24) as u16;
        pkt[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
        let mac = hmac_sha1(a.ha1_key, &pkt);
        push_attr(&mut pkt, ATTR_MESSAGE_INTEGRITY, &mac);
    } else {
        let body_len = (pkt.len() - 20) as u16;
        pkt[2..4].copy_from_slice(&body_len.to_be_bytes());
    }
    pkt
}

pub fn parse_authenticated_message(packet: &[u8], key: &[u8; 16]) -> Option<TurnMessage> {
    if packet.len() < 20 || packet[4..8] != STUN_MAGIC_BYTES {
        return None;
    }
    let end = 20 + usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if end > packet.len() {
        return None;
    }
    let mut offset = 20;
    while offset + 4 <= end {
        let kind = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let len = usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]));
        let next = offset + 4 + ((len + 3) & !3);
        if next > end {
            return None;
        }
        if kind == ATTR_MESSAGE_INTEGRITY {
            if len != 20 {
                return None;
            }
            let mut signed = packet[..offset].to_vec();
            signed[2..4].copy_from_slice(&((next - 20) as u16).to_be_bytes());
            let expected = hmac_sha1(key, &signed);
            let difference = expected.iter().zip(&packet[offset + 4..next])
                .fold(0, |diff, (left, right)| diff | (left ^ right));
            if difference != 0 {
                return None;
            }
            signed[2..4].copy_from_slice(&((offset - 20) as u16).to_be_bytes());
            return parse_turn_message(&signed);
        }
        offset = next;
    }
    None
}

pub fn build_allocate_request(
    tx_id: &[u8; 12],
    lifetime_secs: u32,
    auth: Option<&TurnAuthContext<'_>>,
) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_attr(&mut attrs, ATTR_REQUESTED_TRANSPORT, &[17, 0, 0, 0]); // UDP
    push_attr(&mut attrs, ATTR_LIFETIME, &lifetime_secs.to_be_bytes());
    finalize_stun_turn_packet(MSG_ALLOCATE_REQ, tx_id, &attrs, auth)
}

pub fn build_refresh_request(
    tx_id: &[u8; 12],
    lifetime_secs: u32,
    auth: &TurnAuthContext<'_>,
) -> Vec<u8> {
    build_refresh_packet(tx_id, lifetime_secs, Some(auth))
}

pub fn build_refresh_packet(
    tx_id: &[u8; 12],
    lifetime_secs: u32,
    auth: Option<&TurnAuthContext<'_>>,
) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_attr(&mut attrs, ATTR_LIFETIME, &lifetime_secs.to_be_bytes());
    finalize_stun_turn_packet(MSG_REFRESH_REQ, tx_id, &attrs, auth)
}

pub fn build_create_permission_request(
    tx_id: &[u8; 12],
    peer_ip: IpAddr,
    auth: &TurnAuthContext<'_>,
) -> Vec<u8> {
    let mut attrs = Vec::new();
    let xpeer = encode_xor_addr(SocketAddr::new(peer_ip, 0), tx_id);
    push_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    finalize_stun_turn_packet(MSG_CREATE_PERM_REQ, tx_id, &attrs, Some(auth))
}

pub fn build_channel_bind_request(
    tx_id: &[u8; 12],
    channel_num: u16,
    peer_addr: SocketAddr,
    auth: &TurnAuthContext<'_>,
) -> Vec<u8> {
    let mut attrs = Vec::new();
    let mut ch = [0u8; 4];
    ch[0..2].copy_from_slice(&channel_num.to_be_bytes());
    push_attr(&mut attrs, ATTR_CHANNEL_NUMBER, &ch);
    let xpeer = encode_xor_addr(peer_addr, tx_id);
    push_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    finalize_stun_turn_packet(MSG_CHANNEL_BIND_REQ, tx_id, &attrs, Some(auth))
}

pub fn build_send_indication(peer_addr: SocketAddr, data: &[u8]) -> Vec<u8> {
    let tx_id = new_tx_id();
    let mut attrs = Vec::with_capacity(28 + data.len());
    let xpeer = encode_xor_addr(peer_addr, &tx_id);
    push_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    push_attr(&mut attrs, ATTR_DATA, data);
    finalize_stun_turn_packet(MSG_SEND_IND, &tx_id, &attrs, None)
}

/// Wraps an application datagram in a 4-byte RFC 5766 ChannelData frame (`0x4000..=0x7FFF`).
pub fn wrap_channel_data(channel_num: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&channel_num.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Parses an RFC 5766 ChannelData packet (`first two bits == 0b01`, i.e. `0x4000..=0x7FFF`).
pub fn parse_channel_data(buf: &[u8]) -> Option<(u16, &[u8])> {
    if buf.len() < 4 {
        return None;
    }
    let ch = u16::from_be_bytes([buf[0], buf[1]]);
    if !(0x4000..=0x7FFF).contains(&ch) {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if 4 + len > buf.len() {
        return None;
    }
    Some((ch, &buf[4..4 + len]))
}

#[derive(Debug, Clone)]
pub enum TurnMessage {
    AllocateSuccess {
        tx_id: [u8; 12],
        relayed_addr: SocketAddr,
        lifetime_secs: u32,
    },
    RefreshSuccess {
        tx_id: [u8; 12],
        lifetime_secs: u32,
    },
    CreatePermissionSuccess {
        tx_id: [u8; 12],
    },
    ChannelBindSuccess {
        tx_id: [u8; 12],
    },
    ErrorResponse {
        msg_type: u16,
        tx_id: [u8; 12],
        code: u16,
        reason: String,
        realm: Option<String>,
        nonce: Option<String>,
    },
    DataIndication {
        peer_addr: SocketAddr,
        data: Vec<u8>,
    },
}

pub fn is_turn_control_or_indication(buf: &[u8]) -> bool {
    if buf.len() < 20 || buf[4..8] != STUN_MAGIC_BYTES {
        return false;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    matches!(
        msg_type,
        MSG_ALLOCATE_OK
            | MSG_ALLOCATE_ERR
            | MSG_REFRESH_OK
            | MSG_REFRESH_ERR
            | MSG_CREATE_PERM_OK
            | MSG_CREATE_PERM_ERR
            | MSG_CHANNEL_BIND_OK
            | MSG_CHANNEL_BIND_ERR
            | MSG_DATA_IND
    )
}

pub fn parse_turn_message(buf: &[u8]) -> Option<TurnMessage> {
    if buf.len() < 20 || buf[4..8] != STUN_MAGIC_BYTES {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let body_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if 20 + body_len > buf.len() {
        return None;
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&buf[8..20]);

    let mut relayed_addr = None;
    let mut peer_addr = None;
    let mut data_payload: Option<Vec<u8>> = None;
    let mut lifetime_secs = 600u32;
    let mut realm = None;
    let mut nonce = None;
    let mut err_code = 0u16;
    let mut err_reason = String::new();

    let mut pos = 20usize;
    let end = 20 + body_len;
    while pos + 4 <= end {
        let atype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let alen = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + alen > end {
            break;
        }
        let val = &buf[pos..pos + alen];
        match atype {
            ATTR_XOR_RELAYED_ADDRESS => relayed_addr = decode_xor_addr(val, &tx_id),
            ATTR_XOR_PEER_ADDRESS => peer_addr = decode_xor_addr(val, &tx_id),
            ATTR_DATA => data_payload = Some(val.to_vec()),
            ATTR_LIFETIME if val.len() >= 4 => {
                lifetime_secs = u32::from_be_bytes(val[0..4].try_into().unwrap());
            }
            ATTR_REALM => realm = String::from_utf8(val.to_vec()).ok(),
            ATTR_NONCE => nonce = String::from_utf8(val.to_vec()).ok(),
            ATTR_ERROR_CODE if val.len() >= 4 => {
                let class = (val[2] & 0x07) as u16;
                let num = val[3] as u16;
                err_code = class * 100 + num;
                err_reason = String::from_utf8_lossy(&val[4..]).to_string();
            }
            _ => {}
        }
        pos += (alen + 3) & !3;
    }

    match msg_type {
        MSG_ALLOCATE_OK => Some(TurnMessage::AllocateSuccess {
            tx_id,
            relayed_addr: relayed_addr?,
            lifetime_secs,
        }),
        MSG_REFRESH_OK => Some(TurnMessage::RefreshSuccess {
            tx_id,
            lifetime_secs,
        }),
        MSG_CREATE_PERM_OK => Some(TurnMessage::CreatePermissionSuccess { tx_id }),
        MSG_CHANNEL_BIND_OK => Some(TurnMessage::ChannelBindSuccess { tx_id }),
        MSG_DATA_IND => Some(TurnMessage::DataIndication {
            peer_addr: peer_addr?,
            data: data_payload?,
        }),
        MSG_ALLOCATE_ERR | MSG_REFRESH_ERR | MSG_CREATE_PERM_ERR | MSG_CHANNEL_BIND_ERR => {
            Some(TurnMessage::ErrorResponse {
                msg_type,
                tx_id,
                code: err_code,
                reason: err_reason,
                realm,
                nonce,
            })
        }
        _ => None,
    }
}

/// Encodes one RFC 5766 §11.5 TURN-over-TCP/TLS stream frame (padded to 4-byte boundary for ChannelData).
pub fn encode_turn_tcp_frame(payload: &[u8]) -> Vec<u8> {
    let pad = if parse_channel_data(payload).is_some() {
        (4 - (payload.len() % 4)) % 4
    } else {
        0
    };
    let mut out = Vec::with_capacity(payload.len() + pad);
    out.extend_from_slice(payload);
    out.resize(payload.len() + pad, 0);
    out
}

/// Extracts one complete RFC 5766 §11.5 STUN control message or ChannelData packet from a TCP/TLS stream buffer.
pub fn extract_turn_tcp_frame(buf: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (frame, consumed) = turn_tcp_frame_extent(buf).ok().flatten()?;
    (buf.len() >= consumed).then(|| (buf[..frame].to_vec(), consumed))
}

pub fn turn_tcp_frame_extent(buf: &[u8]) -> std::io::Result<Option<(usize, usize)>> {
    use std::io::{Error, ErrorKind};

    if buf.len() < 4 {
        return Ok(None);
    }
    let first2 = u16::from_be_bytes([buf[0], buf[1]]);
    let len = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
    if (0x4000..=0x7FFF).contains(&first2) {
        return Ok(Some((4 + len, 4 + ((len + 3) & !3))));
    }
    if first2 & 0xc000 != 0 || len % 4 != 0 {
        return Err(Error::new(ErrorKind::InvalidData, "invalid TURN stream frame"));
    }
    if buf.len() < 8 {
        return Ok(None);
    }
    if buf[4..8] != STUN_MAGIC_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "invalid STUN magic cookie"));
    }
    Ok(Some((20 + len, 20 + len)))
}

#[cfg(test)]
mod loopback_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_crypto_vectors_md5_sha1_hmac() {
        // RFC 1321 MD5("abc") = 900150983cd24fb0d6963f7d28e17f72
        assert_eq!(
            hex::encode(md5_digest(b"abc")),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        // RFC 3174 SHA-1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
        assert_eq!(
            hex::encode(sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        // RFC 2202 Test Case 2: HMAC-SHA1("Jefe", "what do ya want for nothing?")
        assert_eq!(
            hex::encode(hmac_sha1(b"Jefe", b"what do ya want for nothing?")),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }

    #[test]
    fn turn_channel_data_and_data_indication_roundtrip() {
        let payload = b"LD-V5-ENCRYPTED-PACKET-TEST";
        let framed = wrap_channel_data(0x4001, payload);
        assert_eq!(framed.len(), 4 + payload.len());
        let (ch, unwrapped) = parse_channel_data(&framed).expect("valid channel data");
        assert_eq!(ch, 0x4001);
        assert_eq!(unwrapped, payload);

        // Verify DataIndication parse
        let peer: SocketAddr = "39.144.124.163:51234".parse().unwrap();
        let tx = new_tx_id();
        let mut attrs = Vec::new();
        push_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &encode_xor_addr(peer, &tx));
        push_attr(&mut attrs, ATTR_DATA, payload);
        let ind = finalize_stun_turn_packet(MSG_DATA_IND, &tx, &attrs, None);
        assert!(is_turn_control_or_indication(&ind));
        match parse_turn_message(&ind).unwrap() {
            TurnMessage::DataIndication { peer_addr, data } => {
                assert_eq!(peer_addr, peer);
                assert_eq!(data, payload);
            }
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn turn_allocate_request_includes_valid_message_integrity() {
        let ha1 = compute_turn_ha1("alice", "strata.local", "secret123");
        let auth = TurnAuthContext {
            username: "alice",
            realm: "strata.local",
            nonce: "nonce-xyz",
            ha1_key: &ha1,
        };
        let tx = [7u8; 12];
        let pkt = build_allocate_request(&tx, 600, Some(&auth));
        assert_eq!(&pkt[0..2], &MSG_ALLOCATE_REQ.to_be_bytes());
        assert_eq!(&pkt[4..8], &STUN_MAGIC_BYTES);
        // Verify trailing MESSAGE-INTEGRITY attribute
        let mi_offset = pkt.len() - 24;
        assert_eq!(
            u16::from_be_bytes([pkt[mi_offset], pkt[mi_offset + 1]]),
            ATTR_MESSAGE_INTEGRITY
        );
        assert_eq!(u16::from_be_bytes([pkt[mi_offset + 2], pkt[mi_offset + 3]]), 20);
        let expected_mac = hmac_sha1(&ha1, &pkt[..mi_offset]);
        assert_eq!(&pkt[mi_offset + 4..], &expected_mac);
    }

    #[test]
    fn turn_relayable_ip_filters_non_public_and_ipv6_targets() {
        for blocked in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.50",
            "127.0.0.1",
            "169.254.10.20",
            "100.64.0.1",
            "198.18.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "2001:db8::1",
            "::ffff:192.168.1.5",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(!is_turn_relayable_ip(ip), "{blocked} must not be relayed via TURN");
        }
        for allowed in ["8.8.8.8", "203.0.113.5", "192.0.2.1", "::ffff:203.0.113.5"] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(is_turn_relayable_ip(ip), "{allowed} should be relayable via TURN");
        }
    }
}
