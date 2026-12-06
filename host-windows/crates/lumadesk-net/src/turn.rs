//! Stage 4 (Route 3A · BYOR): Pure-Rust RFC 5766 / 8656 TURN Client + Cloudflare Realtime TURN Minter.
//! - Zero monthly cost to project author & zero API-key abuse risk: users optionally enter their own
//!   free 1TB/month Cloudflare Realtime TURN token or self-hosted `coturn` credentials.
//! - Shares the single `:47990` UDP socket (`HostServer::run()`) with zero extra open ports.
//! - Implements 1-hop Double-Symmetric-NAT traversal: Host allocates `XOR-RELAYED-ADDRESS` and calls
//!   `CreatePermission(peer_ip)` when a client sends `SignalPunchOffer`; once the first packet arrives
//!   via `DataIndication`, the host auto-upgrades that peer to 4-byte `ChannelData` framing (`0x4000..0x7FFE`)
//!   so all V5 video/audio/ARQ/FEC packets stay strictly within 1200B MTU!

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::discovery::collect_host_ip_inventory;
use crate::stun::{pin_std_udp_to_physical_ipv4, DualUdpSocket};

/// Converts an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) back into canonical `SocketAddr::V4`
/// so HashMap keys and peer comparisons work uniformly regardless of dual-stack socket representation.
#[inline]
pub fn canonical_socket_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                SocketAddr::V6(v6)
            }
        }
        other => other,
    }
}

/// Converts `SocketAddr::V4` to IPv4-mapped IPv6 (`::ffff:a.b.c.d`) when sending through
/// a dual-stack `[::]` UDP socket on Windows (avoids `WSAEAFNOSUPPORT` 10047).
#[inline]
pub fn normalize_addr_for_socket(addr: SocketAddr, local_is_v6: bool) -> SocketAddr {
    if local_is_v6 {
        match addr {
            SocketAddr::V4(v4) => {
                SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
            }
            other => other,
        }
    } else {
        canonical_socket_addr(addr)
    }
}

/// Sends a datagram through `DualUdpSocket` dispatching cleanly to IPv4 or IPv6 socket.
pub async fn send_normalized(
    sock: &DualUdpSocket,
    raw_target: SocketAddr,
    data: &[u8],
) -> std::io::Result<usize> {
    sock.send_to(data, raw_target).await
}

/// Non-blocking `try_send_to` equivalent dispatching cleanly through `DualUdpSocket`.
pub fn try_send_normalized(
    sock: &DualUdpSocket,
    raw_target: SocketAddr,
    data: &[u8],
) -> std::io::Result<usize> {
    sock.try_send_to(data, raw_target)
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
    if buf.len() < 4 {
        return None;
    }
    let first2 = u16::from_be_bytes([buf[0], buf[1]]);
    if (0x4000..=0x7FFF).contains(&first2) {
        let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let pad = (4 - (len % 4)) % 4;
        let total = 4 + len + pad;
        if buf.len() < total {
            return None;
        }
        return Some((buf[..4 + len].to_vec(), total));
    }
    if buf.len() >= 20 && buf[4..8] == STUN_MAGIC_BYTES {
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let total = 20 + msg_len;
        if buf.len() < total {
            return None;
        }
        return Some((buf[..total].to_vec(), total));
    }
    None
}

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

// ---------------------------------------------------------------------------
// TURN Configuration & Cloudflare Realtime TURN API Minter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnIceCredentials {
    pub turn_url: String,
    pub username: String,
    pub credential: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnTestResult {
    pub ok: bool,
    pub mode: String,
    pub server_addr: Option<String>,
    pub relayed_addr: Option<String>,
    pub rtt_ms: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum TurnProviderSpec {
    Off,
    Cloudflare {
        key_id: String,
        api_token: String,
    },
    Custom {
        turn_url: String,
        username: String,
        credential: String,
    },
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

/// Calls Cloudflare Realtime TURN API to mint fresh short-lived TURN credentials (free 1TB/mo per user).
/// Endpoint: `POST https://rtc.live.cloudflare.com/v1/turn/keys/{key_id}/credentials/generate-ice-servers`
pub async fn mint_cloudflare_turn_credentials(
    key_id: &str,
    api_token: &str,
    ttl_secs: u32,
) -> Result<TurnIceCredentials> {
    let key_id = key_id.trim();
    let api_token = api_token.trim();
    if key_id.is_empty() || api_token.is_empty() {
        return Err(anyhow!("请填写 Cloudflare TURN Key ID 和 API Token"));
    }
    let url = format!(
        "https://rtc.live.cloudflare.com/v1/turn/keys/{key_id}/credentials/generate-ice-servers"
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client
        .post(&url)
        .bearer_auth(api_token)
        .json(&serde_json::json!({ "ttl": ttl_secs.clamp(300, 86400) }))
        .send()
        .await
        .context("请求 Cloudflare TURN API 失败（请检查网络连接）")?;

    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "Cloudflare API 返回 HTTP {}: {}",
            status.as_u16(),
            body_text.chars().take(180).collect::<String>()
        ));
    }
    parse_cloudflare_ice_response(&body_text)
}

/// Parses Cloudflare `generate-ice-servers` JSON (supports both single-object and array `iceServers`).
pub fn parse_cloudflare_ice_response(json_str: &str) -> Result<TurnIceCredentials> {
    let v: serde_json::Value = serde_json::from_str(json_str)
        .context("解析 Cloudflare TURN JSON 失败")?;
    let ice = v
        .get("iceServers")
        .ok_or_else(|| anyhow!("Cloudflare 响应缺少 iceServers 字段"))?;

    let entry = if let Some(arr) = ice.as_array() {
        arr.iter()
            .find(|item| {
                item.get("username").is_some() && item.get("credential").is_some()
            })
            .or_else(|| arr.first())
            .ok_or_else(|| anyhow!("Cloudflare iceServers 数组为空"))?
    } else {
        ice
    };

    let username = entry
        .get("username")
        .and_then(|x| x.as_str())
        .ok_or_else(|| anyhow!("Cloudflare 响应缺少 username"))?
        .to_string();
    let credential = entry
        .get("credential")
        .and_then(|x| x.as_str())
        .ok_or_else(|| anyhow!("Cloudflare 响应缺少 credential"))?
        .to_string();

    let mut urls: Vec<String> = Vec::new();
    if let Some(arr) = entry.get("urls").and_then(|x| x.as_array()) {
        for u in arr {
            if let Some(s) = u.as_str() {
                urls.push(s.to_string());
            }
        }
    } else if let Some(s) = entry.get("urls").and_then(|x| x.as_str()) {
        urls.push(s.to_string());
    }

    // Prefer plain UDP TURN (`turn:...:3478?transport=udp`) for ultra-low-latency streaming
    let turn_url = urls
        .iter()
        .find(|u| u.starts_with("turn:") && u.contains("transport=udp"))
        .or_else(|| urls.iter().find(|u| u.starts_with("turn:") && !u.contains("transport=tcp")))
        .or_else(|| urls.iter().find(|u| u.starts_with("turn:")))
        .cloned()
        .unwrap_or_else(|| "turn:turn.cloudflare.com:3478?transport=udp".to_string());

    Ok(TurnIceCredentials {
        turn_url,
        username,
        credential,
    })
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

fn build_refresh_packet(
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

// ---------------------------------------------------------------------------
// Standalone One-Click Connectivity Tester (`POST /api/turn-test`)
// ---------------------------------------------------------------------------

/// Runs a real end-to-end TURN Allocate + immediate Refresh(0) teardown on an ephemeral UDP socket
/// to measure exact RTT and verify Cloudflare Token or `coturn` credentials.
pub async fn test_turn_connectivity(spec: TurnProviderSpec) -> TurnTestResult {
    let (mode_label, ice) = match spec {
        TurnProviderSpec::Off => {
            return TurnTestResult {
                ok: false,
                mode: "off".to_string(),
                server_addr: None,
                relayed_addr: None,
                rtt_ms: None,
                message: "当前已关闭外网中继，请先选择 Cloudflare TURN 或自建 coturn".to_string(),
            };
        }
        TurnProviderSpec::Cloudflare { key_id, api_token } => {
            match mint_cloudflare_turn_credentials(&key_id, &api_token, 600).await {
                Ok(c) => ("cloudflare".to_string(), c),
                Err(e) => {
                    return TurnTestResult {
                        ok: false,
                        mode: "cloudflare".to_string(),
                        server_addr: None,
                        relayed_addr: None,
                        rtt_ms: None,
                        message: format!("Cloudflare 凭据签发失败: {e}"),
                    };
                }
            }
        }
        TurnProviderSpec::Custom {
            turn_url,
            username,
            credential,
        } => {
            if turn_url.trim().is_empty() {
                return TurnTestResult {
                    ok: false,
                    mode: "custom".to_string(),
                    server_addr: None,
                    relayed_addr: None,
                    rtt_ms: None,
                    message: "请填写 TURN 服务器地址（如 turn:your-host:3478）".to_string(),
                };
            }
            (
                "custom".to_string(),
                TurnIceCredentials {
                    turn_url,
                    username,
                    credential,
                },
            )
        }
    };

    let server_addr = match resolve_turn_server_addr(&ice.turn_url) {
        Ok(a) => a,
        Err(e) => {
            return TurnTestResult {
                ok: false,
                mode: mode_label,
                server_addr: None,
                relayed_addr: None,
                rtt_ms: None,
                message: e.to_string(),
            };
        }
    };

    let sock = if server_addr.is_ipv4() {
        let inv = collect_host_ip_inventory();
        match std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            Ok(s) => {
                if inv.tun_proxy_detected {
                    if let Some(ip) = inv.lan_ipv4s.first().and_then(|x| x.parse::<Ipv4Addr>().ok()) {
                        let _ = pin_std_udp_to_physical_ipv4(&s, ip);
                    }
                }
                let _ = s.set_nonblocking(true);
                match UdpSocket::from_std(s) {
                    Ok(ts) => ts,
                    Err(e) => {
                        return TurnTestResult {
                            ok: false,
                            mode: mode_label,
                            server_addr: Some(server_addr.to_string()),
                            relayed_addr: None,
                            rtt_ms: None,
                            message: format!("创建本地测试套接字失败: {e}"),
                        };
                    }
                }
            }
            Err(e) => {
                return TurnTestResult {
                    ok: false,
                    mode: mode_label,
                    server_addr: Some(server_addr.to_string()),
                    relayed_addr: None,
                    rtt_ms: None,
                    message: format!("创建本地测试套接字失败: {e}"),
                };
            }
        }
    } else {
        match UdpSocket::bind("[::]:0").await {
            Ok(s) => s,
            Err(e) => {
                return TurnTestResult {
                    ok: false,
                    mode: mode_label,
                    server_addr: Some(server_addr.to_string()),
                    relayed_addr: None,
                    rtt_ms: None,
                    message: format!("创建本地测试套接字失败: {e}"),
                };
            }
        }
    };

    // Step 1: Unauthenticated Allocate -> expect 401 challenge with REALM & NONCE
    let t0 = Instant::now();
    let tx1 = new_tx_id();
    let req1 = build_allocate_request(&tx1, 600, None);
    let _ = sock.send_to(&req1, server_addr).await;

    let mut buf = [0u8; 2048];
    let resp1 = match tokio::time::timeout(Duration::from_secs(3), sock.recv_from(&mut buf)).await {
        Ok(Ok((n, _))) => parse_turn_message(&buf[..n]),
        _ => {
            if let Some(tls_res) = probe_turn_over_tls_443(&ice, &mode_label).await {
                return tls_res;
            }
            return TurnTestResult {
                ok: false,
                mode: mode_label,
                server_addr: Some(server_addr.to_string()),
                relayed_addr: None,
                rtt_ms: None,
                message: format!("连接 {server_addr} 超时（UDP 3478 及 TLS 443 回落均不可达）"),
            };
        }
    };

    let rtt_ms = t0.elapsed().as_millis() as u64;
    let (realm, nonce) = match resp1 {
        Some(TurnMessage::AllocateSuccess { relayed_addr, .. }) => {
            return TurnTestResult {
                ok: true,
                mode: mode_label,
                server_addr: Some(server_addr.to_string()),
                relayed_addr: Some(relayed_addr.to_string()),
                rtt_ms: Some(rtt_ms),
                message: format!("中继连通成功！已分配公网中继地址 {relayed_addr}（{rtt_ms}ms）"),
            };
        }
        Some(TurnMessage::ErrorResponse {
            code: 401,
            realm: Some(r),
            nonce: Some(n),
            ..
        }) => (r, n),
        Some(TurnMessage::ErrorResponse { code, reason, .. }) => {
            return TurnTestResult {
                ok: false,
                mode: mode_label,
                server_addr: Some(server_addr.to_string()),
                relayed_addr: None,
                rtt_ms: Some(rtt_ms),
                message: format!("TURN 服务器拒绝请求（HTTP/STUN {code}: {reason}）"),
            };
        }
        _ => {
            return TurnTestResult {
                ok: false,
                mode: mode_label,
                server_addr: Some(server_addr.to_string()),
                relayed_addr: None,
                rtt_ms: Some(rtt_ms),
                message: "收到无法识别的 TURN 响应包".to_string(),
            };
        }
    };

    // Step 2: Authenticated Allocate with HMAC-SHA1 MESSAGE-INTEGRITY
    let ha1 = compute_turn_ha1(&ice.username, &realm, &ice.credential);
    let auth = TurnAuthContext {
        username: &ice.username,
        realm: &realm,
        nonce: &nonce,
        ha1_key: &ha1,
    };
    let t1 = Instant::now();
    let tx2 = new_tx_id();
    let req2 = build_allocate_request(&tx2, 600, Some(&auth));
    let _ = sock.send_to(&req2, server_addr).await;

    let resp2 = match tokio::time::timeout(Duration::from_secs(3), sock.recv_from(&mut buf)).await {
        Ok(Ok((n, _))) => parse_turn_message(&buf[..n]),
        _ => None,
    };
    let auth_rtt = t1.elapsed().as_millis() as u64;

    match resp2 {
        Some(TurnMessage::AllocateSuccess { relayed_addr, .. }) => {
            // Release test allocation cleanly with Lifetime = 0
            let tx_rel = new_tx_id();
            let release_pkt = build_refresh_request(&tx_rel, 0, &auth);
            let _ = sock.send_to(&release_pkt, server_addr).await;

            TurnTestResult {
                ok: true,
                mode: mode_label,
                server_addr: Some(server_addr.to_string()),
                relayed_addr: Some(relayed_addr.to_string()),
                rtt_ms: Some(auth_rtt.max(1)),
                message: format!(
                    "中继连通成功！已分配公网地址 {relayed_addr}（延迟 {}ms，可兜底双对称 NAT）",
                    auth_rtt.max(1)
                ),
            }
        }
        Some(TurnMessage::ErrorResponse { code, reason, .. }) => TurnTestResult {
            ok: false,
            mode: mode_label,
            server_addr: Some(server_addr.to_string()),
            relayed_addr: None,
            rtt_ms: Some(auth_rtt),
            message: format!("TURN 认证失败（错误码 {code}: {reason}），请检查账号/Token"),
        },
        _ => TurnTestResult {
            ok: false,
            mode: mode_label,
            server_addr: Some(server_addr.to_string()),
            relayed_addr: None,
            rtt_ms: Some(auth_rtt),
            message: "TURN 认证握手超时".to_string(),
        },
    }
}

/// Phase 3: RFC 5766 §11.5 TURN-over-TLS (`443`) fallback probe used when UDP 3478 is blocked.
async fn probe_turn_over_tls_443(ice: &TurnIceCredentials, mode_label: &str) -> Option<TurnTestResult> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (host, _) = parse_turn_udp_host_port(&ice.turn_url).ok()?;
    let connector = tokio_native_tls::TlsConnector::from(native_tls::TlsConnector::new().ok()?);
    let tcp = tokio::time::timeout(Duration::from_secs(4), tokio::net::TcpStream::connect((host.as_str(), 443)))
        .await
        .ok()?
        .ok()?;
    let mut tls = tokio::time::timeout(Duration::from_secs(4), connector.connect(&host, tcp))
        .await
        .ok()?
        .ok()?;

    let tx1 = new_tx_id();
    let req1 = encode_turn_tcp_frame(&build_allocate_request(&tx1, 600, None));
    tls.write_all(&req1).await.ok()?;

    let mut acc = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let msg1 = loop {
        if let Some((frame, _is_stun)) = extract_turn_tcp_frame(&mut acc) {
            if let Some(m) = parse_turn_message(&frame) {
                break Some(m);
            }
        }
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break None;
        }
        match tokio::time::timeout(rem, tls.read(&mut tmp)).await {
            Ok(Ok(n)) if n > 0 => acc.extend_from_slice(&tmp[..n]),
            _ => break None,
        }
    }?;

    let (realm, nonce) = match msg1 {
        TurnMessage::AllocateSuccess { relayed_addr, .. } => {
            return Some(TurnTestResult {
                ok: true,
                mode: mode_label.to_string(),
                server_addr: Some(format!("{host}:443 (TLS)")),
                relayed_addr: Some(relayed_addr.to_string()),
                rtt_ms: Some(1),
                message: format!("UDP 3478 受限，已自动切换 TURN-over-TLS 443 连通成功！公网中继地址 {relayed_addr}"),
            });
        }
        TurnMessage::ErrorResponse { code: 401, realm: Some(r), nonce: Some(n), .. } => (r, n),
        _ => return None,
    };

    let ha1 = compute_turn_ha1(&ice.username, &realm, &ice.credential);
    let auth = TurnAuthContext {
        username: &ice.username,
        realm: &realm,
        nonce: &nonce,
        ha1_key: &ha1,
    };
    let t1 = Instant::now();
    let tx2 = new_tx_id();
    let req2 = encode_turn_tcp_frame(&build_allocate_request(&tx2, 600, Some(&auth)));
    tls.write_all(&req2).await.ok()?;

    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    let msg2 = loop {
        if let Some((frame, _)) = extract_turn_tcp_frame(&mut acc) {
            if let Some(m) = parse_turn_message(&frame) {
                break Some(m);
            }
        }
        let rem = deadline2.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break None;
        }
        match tokio::time::timeout(rem, tls.read(&mut tmp)).await {
            Ok(Ok(n)) if n > 0 => acc.extend_from_slice(&tmp[..n]),
            _ => break None,
        }
    }?;

    let auth_rtt = (t1.elapsed().as_millis() as u64).max(1);
    match msg2 {
        TurnMessage::AllocateSuccess { relayed_addr, .. } => {
            let tx_rel = new_tx_id();
            let rel = encode_turn_tcp_frame(&build_refresh_request(&tx_rel, 0, &auth));
            let _ = tls.write_all(&rel).await;
            Some(TurnTestResult {
                ok: true,
                mode: mode_label.to_string(),
                server_addr: Some(format!("{host}:443 (TLS)")),
                relayed_addr: Some(relayed_addr.to_string()),
                rtt_ms: Some(auth_rtt),
                message: format!(
                    "UDP 3478 受限，已自动回落 TURN-over-TLS 443 连通成功！公网中继地址 {relayed_addr}（延迟 {auth_rtt}ms）"
                ),
            })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Live Shared-Socket TURN Relay Manager (`HostServer::run()` + UDP Pacer)
// ---------------------------------------------------------------------------

struct LiveAllocation {
    server_addr: SocketAddr,
    relayed_addr: SocketAddr,
    ice: TurnIceCredentials,
    realm: String,
    nonce: String,
    ha1: [u8; 16],
    expires_at: Instant,
    next_channel: u16,
    next_keepalive_bind: Instant,
    peer_to_chan: HashMap<SocketAddr, (u16, bool)>, // (channel_num, bound_confirmed)
    chan_to_peer: HashMap<u16, SocketAddr>,
    permitted_ips: HashMap<IpAddr, Instant>,
}

/// Thread-safe TURN relay state shared across `HostServer::run()`, `signaling.rs`, and `strata-udp-pacer`.
#[derive(Clone)]
pub struct TurnRelayManager {
    inner: Arc<Mutex<Option<LiveAllocation>>>,
    enabled: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Default for TurnRelayManager {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            enabled: Arc::new(tokio::sync::watch::Sender::new(true)),
        }
    }
}

impl TurnRelayManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.send_if_modified(|current| {
            if *current == enabled {
                return false;
            }
            *current = enabled;
            true
        });
    }

    pub(crate) fn is_enabled(&self) -> bool {
        *self.enabled.borrow()
    }

    pub(crate) fn watch_enabled(&self) -> tokio::sync::watch::Receiver<bool> {
        self.enabled.subscribe()
    }

    pub fn is_active(&self) -> bool {
        let g = self.inner.lock().unwrap();
        self.is_enabled() && g.as_ref().is_some_and(|a| Instant::now() < a.expires_at)
    }

    pub fn active_relayed_addr(&self) -> Option<String> {
        let g = self.inner.lock().unwrap();
        g.as_ref()
            .filter(|a| self.is_enabled() && Instant::now() < a.expires_at)
            .map(|a| a.relayed_addr.to_string())
    }

    pub fn active_ice_credentials(&self) -> Option<TurnIceCredentials> {
        let g = self.inner.lock().unwrap();
        g.as_ref()
            .filter(|a| self.is_enabled() && Instant::now() < a.expires_at)
            .map(|a| a.ice.clone())
    }

    pub fn server_addr(&self) -> Option<SocketAddr> {
        self.inner.lock().unwrap().as_ref().map(|a| a.server_addr)
    }

    pub fn is_from_server(&self, raw_peer: SocketAddr) -> bool {
        let canon = canonical_socket_addr(raw_peer);
        self.inner
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|a| canonical_socket_addr(a.server_addr) == canon)
    }

    pub fn update_nonce(&self, new_nonce: String) {
        if let Some(a) = self.inner.lock().unwrap().as_mut() {
            a.nonce = new_nonce;
        }
    }

    /// Builds periodic `CreatePermission` (every 200s) and `ChannelBind` (every 420s) keepalive packets
    /// so long-lived TURN relays never silently drop traffic after 5–10 minutes per RFC 5766.
    pub fn build_keepalive_packets(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        let mut g = self.inner.lock().unwrap();
        let Some(a) = g.as_mut() else {
            return out;
        };
        let auth = TurnAuthContext {
            username: &a.ice.username,
            realm: &a.realm,
            nonce: &a.nonce,
            ha1_key: &a.ha1,
        };
        let now = Instant::now();
        let ips: Vec<IpAddr> = a
            .permitted_ips
            .iter()
            .filter_map(|(&ip, &ts)| {
                if now.duration_since(ts) < Duration::from_secs(600) && ts.elapsed() >= Duration::from_secs(200) {
                    Some(ip)
                } else {
                    None
                }
            })
            .collect();
        for ip in ips {
            a.permitted_ips.insert(ip, now);
            let tx = new_tx_id();
            out.push((a.server_addr, build_create_permission_request(&tx, ip, &auth)));
        }
        if a.next_keepalive_bind.elapsed() >= Duration::from_secs(420) {
            a.next_keepalive_bind = now;
            for (&peer, &(ch, _)) in &a.peer_to_chan {
                let tx = new_tx_id();
                out.push((a.server_addr, build_channel_bind_request(&tx, ch, peer, &auth)));
            }
        }
        out
    }

    pub fn clear(&self) {
        *self.inner.lock().unwrap() = None;
    }

    pub fn install_allocation(
        &self,
        server_addr: SocketAddr,
        relayed_addr: SocketAddr,
        ice: TurnIceCredentials,
        realm: String,
        nonce: String,
        ha1: [u8; 16],
        lifetime_secs: u32,
    ) {
        let mut g = self.inner.lock().unwrap();
        *g = Some(LiveAllocation {
            server_addr: canonical_socket_addr(server_addr),
            relayed_addr: canonical_socket_addr(relayed_addr),
            ice,
            realm,
            nonce,
            ha1,
            expires_at: Instant::now() + Duration::from_secs(lifetime_secs.max(60) as u64),
            next_channel: 0x4000,
            next_keepalive_bind: Instant::now(),
            peer_to_chan: HashMap::new(),
            chan_to_peer: HashMap::new(),
            permitted_ips: HashMap::new(),
        });
    }

    pub fn update_refresh(&self, lifetime_secs: u32) {
        if let Some(a) = self.inner.lock().unwrap().as_mut() {
            a.expires_at = Instant::now() + Duration::from_secs(lifetime_secs.max(60) as u64);
        }
    }

    /// Builds a `Refresh` packet if an active allocation exists.
    pub fn build_refresh_packet(&self, lifetime_secs: u32) -> Option<(SocketAddr, Vec<u8>)> {
        let g = self.inner.lock().unwrap();
        let a = g.as_ref()?;
        let auth = TurnAuthContext {
            username: &a.ice.username,
            realm: &a.realm,
            nonce: &a.nonce,
            ha1_key: &a.ha1,
        };
        let tx = new_tx_id();
        let auth = (!a.realm.is_empty()).then_some(&auth);
        Some((a.server_addr, build_refresh_packet(&tx, lifetime_secs, auth)))
    }

    /// Builds a `CreatePermission` packet for a remote client's public IP (called on `SignalPunchOffer`).
    /// Per RFC 5766 §8, permission is IP-scoped, allowing ANY port from a Symmetric NAT client to reach `R_host`!
    pub fn build_permission_packet(&self, peer_ip: IpAddr) -> Option<(SocketAddr, Vec<u8>)> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap();
        let a = g.as_mut()?;
        if let Some(ts) = a.permitted_ips.get(&peer_ip) {
            if ts.elapsed() < Duration::from_secs(180) {
                return None;
            }
        }
        a.permitted_ips.insert(peer_ip, Instant::now());
        let auth = TurnAuthContext {
            username: &a.ice.username,
            realm: &a.realm,
            nonce: &a.nonce,
            ha1_key: &a.ha1,
        };
        let tx = new_tx_id();
        Some((a.server_addr, build_create_permission_request(&tx, peer_ip, &auth)))
    }

    /// Registers a peer discovered via TURN `DataIndication` and returns a `ChannelBind` request
    /// to upgrade it to 4-byte `ChannelData` framing.
    pub fn register_relayed_peer(&self, raw_peer: SocketAddr) -> Option<(SocketAddr, Vec<u8>)> {
        let peer_addr = canonical_socket_addr(raw_peer);
        let mut g = self.inner.lock().unwrap();
        let a = g.as_mut()?;
        a.permitted_ips.insert(peer_addr.ip(), Instant::now());
        if let Some(&(ch, _)) = a.peer_to_chan.get(&peer_addr) {
            let auth = TurnAuthContext {
                username: &a.ice.username,
                realm: &a.realm,
                nonce: &a.nonce,
                ha1_key: &a.ha1,
            };
            let tx = new_tx_id();
            return Some((a.server_addr, build_channel_bind_request(&tx, ch, peer_addr, &auth)));
        }
        let ch = a.next_channel;
        a.next_channel = if ch >= 0x7FFE { 0x4000 } else { ch + 1 };
        a.peer_to_chan.insert(peer_addr, (ch, false));
        a.chan_to_peer.insert(ch, peer_addr);
        let auth = TurnAuthContext {
            username: &a.ice.username,
            realm: &a.realm,
            nonce: &a.nonce,
            ha1_key: &a.ha1,
        };
        let tx = new_tx_id();
        Some((a.server_addr, build_channel_bind_request(&tx, ch, peer_addr, &auth)))
    }

    pub fn mark_all_channels_bound(&self) {
        if let Some(a) = self.inner.lock().unwrap().as_mut() {
            for entry in a.peer_to_chan.values_mut() {
                entry.1 = true;
            }
        }
    }

    pub fn lookup_channel_peer(&self, channel_num: u16) -> Option<SocketAddr> {
        self.inner
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|a| a.chan_to_peer.get(&channel_num).copied())
    }

    /// If `peer_addr` is communicating through our TURN relay, wraps `payload` in 4-byte `ChannelData`
    /// (or `SendIndication` before `ChannelBind` completes) and returns `Some((turn_server_addr, wrapped))`.
    /// Otherwise returns `None` (direct LAN/IPv6/STUN send).
    pub fn wrap_outbound_if_relayed(
        &self,
        raw_peer: SocketAddr,
        payload: &[u8],
    ) -> Option<(SocketAddr, Vec<u8>)> {
        if !self.is_enabled() {
            return None;
        }
        let peer_addr = canonical_socket_addr(raw_peer);
        let g = self.inner.lock().unwrap();
        let a = g.as_ref()?;
        let &(ch, bound) = a.peer_to_chan.get(&peer_addr)?;
        if bound {
            Some((a.server_addr, wrap_channel_data(ch, payload)))
        } else {
            Some((a.server_addr, build_send_indication(peer_addr, payload)))
        }
    }
}

type TurnResponses = tokio::sync::mpsc::Receiver<(SocketAddr, TurnMessage)>;

async fn exchange_turn_request(
    udp_socket: &DualUdpSocket,
    server: SocketAddr,
    request: &[u8],
    replies: &mut TurnResponses,
    timeout: Duration,
) -> std::io::Result<Option<TurnMessage>> {
    let tx_id = &request[8..20];
    let allocate = request[..2] == MSG_ALLOCATE_REQ.to_be_bytes();
    let expected_error = if allocate { MSG_ALLOCATE_ERR } else { MSG_REFRESH_ERR };
    let deadline = tokio::time::Instant::now() + timeout;
    let mut retry_delay = Duration::from_millis(500);
    loop {
        send_normalized(udp_socket, server, request).await?;
        let retry_at = (tokio::time::Instant::now() + retry_delay).min(deadline);
        while tokio::time::Instant::now() < retry_at {
            let Ok(Some((source, response))) = tokio::time::timeout_at(retry_at, replies.recv()).await else {
                break;
            };
            if canonical_socket_addr(source) != canonical_socket_addr(server) {
                continue;
            }
            let matched = match &response {
                TurnMessage::AllocateSuccess { tx_id: id, .. } => allocate && id == tx_id,
                TurnMessage::RefreshSuccess { tx_id: id, .. } => !allocate && id == tx_id,
                TurnMessage::ErrorResponse { msg_type, tx_id: id, .. } => {
                    *msg_type == expected_error && id == tx_id
                }
                _ => false,
            };
            if matched {
                return Ok(Some(response));
            }
        }
        if tokio::time::Instant::now() >= deadline || replies.is_closed() {
            return Ok(None);
        }
        // Retransmit the same transaction so the server can replay a lost Allocate success.
        retry_delay *= 2;
    }
}

fn release_confirmed(response: &TurnMessage) -> bool {
    matches!(response, TurnMessage::RefreshSuccess { lifetime_secs: 0, .. }
        | TurnMessage::ErrorResponse { code: 437, .. })
}

async fn release_live_allocation(
    udp_socket: &DualUdpSocket,
    turn_mgr: &TurnRelayManager,
    replies: &mut TurnResponses,
) -> bool {
    let mut released = true;
    let retry_timeout = Duration::from_millis(800);
    if let Some((server, request)) = turn_mgr.build_refresh_packet(0) {
        let mut response = exchange_turn_request(udp_socket, server, &request, replies, retry_timeout).await;
        if let Ok(Some(TurnMessage::ErrorResponse { code: 438, nonce: Some(nonce), .. })) = &response {
            turn_mgr.update_nonce(nonce.clone());
            if let Some((server, request)) = turn_mgr.build_refresh_packet(0) {
                response = exchange_turn_request(udp_socket, server, &request, replies, retry_timeout).await;
            }
        }
        released = matches!(response, Ok(Some(ref reply)) if release_confirmed(reply));
        if released {
            info!("TURN relay allocation released");
        } else {
            warn!("TURN relay release was not confirmed; the allocation will expire at the server");
        }
    }
    turn_mgr.clear();
    released
}

/// Spawns the shared-socket BYOR TURN lifecycle manager:
/// Watches `HostStateStore` settings (`turn_mode`), mints Cloudflare credentials or loads custom `coturn`,
/// performs RFC 5766 `Allocate` on the shared `:47990` UDP socket, and keeps the relay alive via `Refresh`.
pub(crate) fn spawn_turn_relay_daemon(
    store: crate::state::HostStateStore,
    udp_socket: Arc<DualUdpSocket>,
    turn_mgr: TurnRelayManager,
    mut turn_ctrl_rx: TurnResponses,
) -> tokio::sync::mpsc::Sender<std::sync::mpsc::Sender<bool>> {
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<std::sync::mpsc::Sender<bool>>(1);
    tokio::spawn(async move {
        let mut relay_enabled = turn_mgr.watch_enabled();
        let mut last_cfg_fingerprint = String::new();
        let mut last_refresh = Instant::now();
        let mut next_attempt = Instant::now();
        let mut allocation_conflict = None;
        let conflict_backoff = Duration::from_secs(120);
        let allocate_timeout = Duration::from_secs(3);

        let shutdown = 'relay: loop {
            tokio::select! {
                biased;
                request = shutdown_rx.recv() => break request,
                _ = relay_enabled.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }

            let spec = if turn_mgr.is_enabled() { store.resolved_turn_spec() } else { TurnProviderSpec::Off };
            let fp = match &spec {
                TurnProviderSpec::Off => "off".to_string(),
                TurnProviderSpec::Cloudflare { key_id, api_token } => {
                    let h = hex::encode(Sha256::digest(api_token.as_bytes()));
                    format!("cf:{key_id}:{h}")
                }
                TurnProviderSpec::Custom {
                    turn_url,
                    username,
                    credential,
                } => {
                    let h = hex::encode(Sha256::digest(credential.as_bytes()));
                    format!("custom:{turn_url}:{username}:{h}")
                }
            };

            if fp != last_cfg_fingerprint {
                last_cfg_fingerprint = fp;
                release_live_allocation(&udp_socket, &turn_mgr, &mut turn_ctrl_rx).await;
                next_attempt = Instant::now();
            }

            if matches!(spec, TurnProviderSpec::Off) {
                while turn_ctrl_rx.try_recv().is_ok() {}
                continue;
            }

            // Drain any asynchronous ChannelBind / Refresh / 438 Stale-Nonce confirmations
            while let Ok((source, msg)) = turn_ctrl_rx.try_recv() {
                if !turn_mgr.is_from_server(source) {
                    continue;
                }
                match msg {
                    TurnMessage::ChannelBindSuccess { .. } => {
                        turn_mgr.mark_all_channels_bound();
                    }
                    TurnMessage::RefreshSuccess { lifetime_secs, .. } if lifetime_secs > 0 => {
                        turn_mgr.update_refresh(lifetime_secs);
                    }
                    TurnMessage::ErrorResponse {
                        code: 438,
                        msg_type,
                        nonce: Some(new_nonce),
                        ..
                    } if msg_type != MSG_ALLOCATE_ERR => {
                        info!("TURN 438 Stale Nonce received, updating nonce & retrying Refresh");
                        turn_mgr.update_nonce(new_nonce);
                        if let Some((srv, pkt)) = turn_mgr.build_refresh_packet(600) {
                            let _ = send_normalized(&udp_socket, srv, &pkt).await;
                        }
                    }
                    TurnMessage::ErrorResponse { code: 437, msg_type, .. } if msg_type != MSG_ALLOCATE_ERR => {
                        warn!("TURN Allocation mismatch/expired (437), forcing clean re-allocate");
                        turn_mgr.clear();
                    }
                    _ => {}
                }
            }

            // Periodic Refresh (every 220s) + CreatePermission / ChannelBind keepalives
            if turn_mgr.is_active() {
                if last_refresh.elapsed() >= Duration::from_secs(220) {
                    if let Some((srv, pkt)) = turn_mgr.build_refresh_packet(600) {
                        let _ = send_normalized(&udp_socket, srv, &pkt).await;
                        last_refresh = Instant::now();
                        debug!("Sent TURN Refresh keepalive to {srv}");
                    }
                }
                for (srv, pkt) in turn_mgr.build_keepalive_packets() {
                    let _ = send_normalized(&udp_socket, srv, &pkt).await;
                }
                continue;
            }

            // Backoff between Allocate retries (15s)
            if Instant::now() < next_attempt {
                continue;
            }
            next_attempt = Instant::now() + Duration::from_secs(15);

            let ice = match &spec {
                TurnProviderSpec::Cloudflare { key_id, api_token } => {
                    let credentials = tokio::select! {
                        request = shutdown_rx.recv() => break 'relay request,
                        _ = relay_enabled.changed() => continue 'relay,
                        result = mint_cloudflare_turn_credentials(key_id, api_token, 43_200) => result,
                    };
                    match credentials {
                        Ok(c) => c,
                        Err(e) => {
                            warn!("BYOR Cloudflare TURN credential mint failed: {e}");
                            continue;
                        }
                    }
                }
                TurnProviderSpec::Custom {
                    turn_url,
                    username,
                    credential,
                } => TurnIceCredentials {
                    turn_url: turn_url.clone(),
                    username: username.clone(),
                    credential: credential.clone(),
                },
                TurnProviderSpec::Off => continue,
            };

            let Ok(server_addr) = resolve_turn_server_addr(&ice.turn_url) else {
                warn!("BYOR TURN DNS resolve failed for {}", ice.turn_url);
                continue;
            };
            if let Some((server, until)) = allocation_conflict {
                if server == server_addr && Instant::now() < until {
                    next_attempt = until;
                    continue;
                }
            }

            // Drain stale messages before Allocate handshake
            while turn_ctrl_rx.try_recv().is_ok() {}

            let tx1 = new_tx_id();
            let req1 = build_allocate_request(&tx1, 600, None);
            let resp1 = match exchange_turn_request(&udp_socket, server_addr, &req1, &mut turn_ctrl_rx, allocate_timeout).await {
                Ok(Some(message)) => message,
                _ => {
                    warn!("BYOR TURN Allocate step 1 timed out ({server_addr})");
                    continue;
                }
            };

            let (realm, nonce) = match resp1 {
                TurnMessage::AllocateSuccess {
                    relayed_addr,
                    lifetime_secs,
                    ..
                } => {
                    turn_mgr.install_allocation(
                        server_addr,
                        relayed_addr,
                        ice,
                        String::new(),
                        String::new(),
                        [0u8; 16],
                        lifetime_secs,
                    );
                    last_refresh = Instant::now();
                    info!("BYOR TURN relay online (unauth): {relayed_addr}");
                    continue;
                }
                TurnMessage::ErrorResponse {
                    code: 401,
                    realm: Some(r),
                    nonce: Some(n),
                    ..
                } => (r, n),
                TurnMessage::ErrorResponse { code: 437, .. } => {
                    warn!("TURN Allocate conflict (437); waiting before retrying the shared port");
                    next_attempt = Instant::now() + conflict_backoff;
                    allocation_conflict = Some((server_addr, next_attempt));
                    continue;
                }
                other => {
                    warn!("BYOR TURN Allocate step 1 unexpected response: {:?}", other);
                    continue;
                }
            };

            if !turn_mgr.is_enabled() {
                continue;
            }
            let ha1 = compute_turn_ha1(&ice.username, &realm, &ice.credential);
            let auth = TurnAuthContext {
                username: &ice.username,
                realm: &realm,
                nonce: &nonce,
                ha1_key: &ha1,
            };
            let tx2 = new_tx_id();
            let req2 = build_allocate_request(&tx2, 600, Some(&auth));
            match exchange_turn_request(&udp_socket, server_addr, &req2, &mut turn_ctrl_rx, allocate_timeout).await {
                Ok(Some(TurnMessage::AllocateSuccess {
                    relayed_addr,
                    lifetime_secs,
                    ..
                })) => {
                    turn_mgr.install_allocation(
                        server_addr,
                        relayed_addr,
                        ice,
                        realm,
                        nonce,
                        ha1,
                        lifetime_secs,
                    );
                    last_refresh = Instant::now();
                    info!(
                        "BYOR TURN relay ONLINE via {server_addr} -> relayed={relayed_addr} (lifetime={lifetime_secs}s)"
                    );
                }
                Ok(Some(TurnMessage::ErrorResponse { code: 437, .. })) => {
                    warn!("TURN Allocate conflict (437); waiting before retrying the shared port");
                    next_attempt = Instant::now() + conflict_backoff;
                    allocation_conflict = Some((server_addr, next_attempt));
                }
                Ok(Some(TurnMessage::ErrorResponse { code, .. })) => {
                    warn!("BYOR TURN Allocate auth failed ({code})");
                }
                _ => {
                    warn!("BYOR TURN Allocate auth timed out ({server_addr})");
                    // The request may have succeeded even though its response was lost.
                    let refresh = build_refresh_request(&new_tx_id(), 0, &auth);
                    let _ = exchange_turn_request(
                        &udp_socket, server_addr, &refresh, &mut turn_ctrl_rx, Duration::from_millis(800),
                    ).await;
                }
            }
        };
        let released = release_live_allocation(&udp_socket, &turn_mgr, &mut turn_ctrl_rx).await;
        if let Some(ack) = shutdown {
            let _ = ack.send(released);
        }
    });
    shutdown_tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn allocate_retries_same_transaction_after_lost_reply() {
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = relay.local_addr().unwrap();
        let host = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let host_addr = host.local_addr().unwrap();
        let socket = DualUdpSocket::from_v4(host);
        let (reply, mut responses) = tokio::sync::mpsc::channel(4);
        let id = new_tx_id();
        let request = build_allocate_request(&id, 600, None);
        let relay_task = tokio::spawn(async move {
            let mut buf = [0; 1024];
            let (length, sender) = relay.recv_from(&mut buf).await.unwrap();
            let first = buf[..length].to_vec();
            assert_eq!(sender, host_addr);
            // A reply from an earlier transaction cannot end this Allocate exchange.
            let old_response = TurnMessage::ErrorResponse {
                msg_type: MSG_ALLOCATE_ERR,
                tx_id: new_tx_id(),
                code: 437,
                reason: String::new(),
                realm: None,
                nonce: None,
            };
            reply.send((server, old_response)).await.unwrap();
            let (length, sender) = relay.recv_from(&mut buf).await.unwrap();
            assert_eq!(sender, host_addr);
            assert_eq!(&buf[..length], first);
            let success = TurnMessage::AllocateSuccess {
                tx_id: id,
                relayed_addr: server,
                lifetime_secs: 600,
            };
            let unrelated = TurnMessage::RefreshSuccess { tx_id: id, lifetime_secs: 600 };
            reply.send((server, unrelated)).await.unwrap();
            let old_response_from_another_server = TurnMessage::ErrorResponse {
                msg_type: MSG_ALLOCATE_ERR,
                tx_id: id,
                code: 437,
                reason: String::new(),
                realm: None,
                nonce: None,
            };
            reply.send(("127.0.0.1:1".parse().unwrap(), old_response_from_another_server)).await.unwrap();
            reply.send((server, success)).await.unwrap();
        });
        let response = exchange_turn_request(&socket, server, &request, &mut responses, Duration::from_secs(2))
            .await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), relay_task).await.unwrap().unwrap();
        assert!(matches!(response, Some(TurnMessage::AllocateSuccess { tx_id, .. }) if tx_id == id));
    }

    #[tokio::test]
    async fn relay_release_waits_for_confirmation_and_retries_stale_nonce() {
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = relay.local_addr().unwrap();
        let host = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let host_addr = host.local_addr().unwrap();
        let socket = DualUdpSocket::from_v4(host);
        let (reply, mut responses) = tokio::sync::mpsc::channel(4);
        let manager = TurnRelayManager::new();
        let ice = TurnIceCredentials {
            turn_url: format!("turn:{server}"),
            username: "fixture-user".into(),
            credential: "fixture-password".into(),
        };
        manager.install_allocation(server, server, ice, "fixture-realm".into(), "old-nonce".into(), [0; 16], 600);
        let observed_manager = manager.clone();
        let relay_task = tokio::spawn(async move {
            let mut buf = [0; 1024];
            let (length, sender) = relay.recv_from(&mut buf).await.unwrap();
            assert_eq!(sender, host_addr);
            assert_eq!(&buf[..2], &MSG_REFRESH_REQ.to_be_bytes());
            assert_eq!(&buf[20..28], &[0, 0x0d, 0, 4, 0, 0, 0, 0]); // LIFETIME=0
            assert!(buf[..length].windows(9).any(|bytes| bytes == b"old-nonce"));
            let first_id: [u8; 12] = buf[8..20].try_into().unwrap();
            let stale = TurnMessage::ErrorResponse {
                msg_type: MSG_REFRESH_ERR,
                tx_id: first_id,
                code: 438,
                reason: String::new(),
                realm: None,
                nonce: Some("new-nonce".into()),
            };
            reply.send((server, stale)).await.unwrap();
            let (length, sender) = relay.recv_from(&mut buf).await.unwrap();
            assert_eq!(sender, host_addr);
            assert_eq!(&buf[20..28], &[0, 0x0d, 0, 4, 0, 0, 0, 0]);
            assert!(buf[..length].windows(9).any(|bytes| bytes == b"new-nonce"));
            let tx_id: [u8; 12] = buf[8..20].try_into().unwrap();
            assert_ne!(tx_id, first_id);
            assert!(observed_manager.is_active());
            reply.send((server, TurnMessage::RefreshSuccess { tx_id, lifetime_secs: 0 })).await.unwrap();
        });
        assert!(release_live_allocation(&socket, &manager, &mut responses).await);
        assert!(!manager.is_active());
        tokio::time::timeout(Duration::from_secs(2), relay_task).await.unwrap().unwrap();
    }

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
    fn cloudflare_ice_json_parses_both_object_and_array() {
        let obj_json = r#"{
            "iceServers": {
                "urls": [
                    "stun:stun.cloudflare.com:3478",
                    "turn:turn.cloudflare.com:3478?transport=udp",
                    "turn:turn.cloudflare.com:3478?transport=tcp"
                ],
                "username": "cf-user-123",
                "credential": "cf-secret-xyz"
            }
        }"#;
        let c1 = parse_cloudflare_ice_response(obj_json).unwrap();
        assert_eq!(c1.turn_url, "turn:turn.cloudflare.com:3478?transport=udp");
        assert_eq!(c1.username, "cf-user-123");
        assert_eq!(c1.credential, "cf-secret-xyz");

        let arr_json = r#"{
            "iceServers": [
                { "urls": ["stun:stun.cloudflare.com:3478"] },
                { "urls": ["turn:turn.cloudflare.com:3478?transport=udp"], "username": "u2", "credential": "p2" }
            ]
        }"#;
        let c2 = parse_cloudflare_ice_response(arr_json).unwrap();
        assert_eq!(c2.username, "u2");
        assert_eq!(c2.credential, "p2");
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
    fn turn_tcp_tls_stream_framing_roundtrips_stun_and_channel_data() {
        let ch_pkt = wrap_channel_data(0x4002, b"12345");
        let framed = encode_turn_tcp_frame(&ch_pkt);
        assert_eq!(framed.len() % 4, 0);
        let mut combined = framed.clone();
        let req = build_allocate_request(&[9u8; 12], 600, None);
        combined.extend_from_slice(&req);

        let (p1, c1) = extract_turn_tcp_frame(&combined).unwrap();
        assert_eq!(p1, ch_pkt);
        let (p2, c2) = extract_turn_tcp_frame(&combined[c1..]).unwrap();
        assert_eq!(p2, req);
        assert_eq!(c1 + c2, combined.len());
    }
}
