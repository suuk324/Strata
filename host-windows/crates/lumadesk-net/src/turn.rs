//! Stage 4 (Route 3A · BYOR): Pure-Rust RFC 5766 / 8656 TURN Client + Cloudflare Realtime TURN Minter.
//! - Zero monthly cost to project author & zero API-key abuse risk: users optionally enter their own
//!   free 1TB/month Cloudflare Realtime TURN token or self-hosted `coturn` credentials.
//! - Shares the single `:47990` UDP socket (`HostServer::run()`) with zero extra open ports.
//! - Implements 1-hop Double-Symmetric-NAT traversal: Host allocates `XOR-RELAYED-ADDRESS` and calls
//!   `CreatePermission(peer_ip)` when a client sends `SignalPunchOffer`; once the first packet arrives
//!   via `DataIndication`, the host auto-upgrades that peer to 4-byte `ChannelData` framing (`0x4000..0x7FFE`)
//!   so all V5 video/audio/ARQ/FEC packets stay strictly within 1200B MTU!

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tracing::{info, warn};

pub use lumadesk_proto::turn::*;

pub(crate) type StreamFrames = tokio::sync::mpsc::Sender<(SocketAddr, Vec<u8>)>;
const STREAM_VIDEO_CAPACITY: usize = 64;
const STREAM_WRITE_STALL: Duration = Duration::from_secs(10);
const STREAM_REFRESH_INTERVAL: Duration = Duration::from_secs(90);

struct StreamSender {
    high_tx: mpsc::UnboundedSender<Vec<u8>>,
    video_tx: mpsc::Sender<Vec<u8>>,
}

impl StreamSender {
    fn is_closed(&self) -> bool {
        self.high_tx.is_closed()
    }

    fn send(&self, packet: &[u8], video: bool) -> std::io::Result<usize> {
        if video {
            self.video_tx.try_send(packet.to_vec()).map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => std::io::ErrorKind::WouldBlock,
                mpsc::error::TrySendError::Closed(_) => std::io::ErrorKind::BrokenPipe,
            })?;
        } else {
            self.high_tx.send(packet.to_vec()).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        }
        Ok(packet.len())
    }
}

trait TurnStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> TurnStream for T {}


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

// ---------------------------------------------------------------------------
// TURN Configuration & Cloudflare Realtime TURN API Minter
// ---------------------------------------------------------------------------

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RelayRequest {
    Permission(IpAddr),
    Bind(SocketAddr),
    Refresh,
}

impl RelayRequest {
    fn error_type(self) -> u16 {
        match self {
            Self::Permission(_) => MSG_CREATE_PERM_ERR,
            Self::Bind(_) => MSG_CHANNEL_BIND_ERR,
            Self::Refresh => MSG_REFRESH_ERR,
        }
    }
}

type RelayPacket = (SocketAddr, Vec<u8>);

struct LiveAllocation {
    server_addr: SocketAddr,
    relayed_addr: SocketAddr,
    ice: TurnIceCredentials,
    realm: String,
    nonce: String,
    ha1: [u8; 16],
    expires_at: Instant,
    last_refresh_at: Instant,
    next_channel: u16,
    next_keepalive_bind: Instant,
    peer_to_chan: HashMap<SocketAddr, (u16, bool)>, // (channel_num, bound_confirmed)
    chan_to_peer: HashMap<u16, SocketAddr>,
    permitted_ips: HashMap<IpAddr, Instant>,
    pending: HashMap<RelayRequest, ([u8; 12], Instant)>,
    ice_issued_at: Instant,
    stream: Option<StreamSender>,
    transport: &'static str,
}

impl LiveAllocation {
    fn is_live(&self) -> bool {
        Instant::now() < self.expires_at && self.stream.as_ref().is_none_or(|stream| !stream.is_closed())
    }

    fn send_request(&mut self, request: RelayRequest) -> RelayPacket {
        let tx = new_tx_id();
        self.pending.insert(request, (tx, Instant::now()));
        self.request_packet(request, tx)
    }

    fn request_packet(&self, request: RelayRequest, tx: [u8; 12]) -> RelayPacket {
        let auth = TurnAuthContext {
            username: &self.ice.username,
            realm: &self.realm,
            nonce: &self.nonce,
            ha1_key: &self.ha1,
        };
        let packet = match request {
            RelayRequest::Permission(ip) => build_create_permission_request(&tx, ip, &auth),
            RelayRequest::Bind(peer) => {
                build_channel_bind_request(&tx, self.peer_to_chan[&peer].0, peer, &auth)
            }
            RelayRequest::Refresh => {
                build_refresh_packet(&tx, 600, (!self.realm.is_empty()).then_some(&auth))
            }
        };
        (self.server_addr, packet)
    }
}

/// Thread-safe TURN relay state shared across `HostServer::run()`, `signaling.rs`, and `strata-udp-pacer`.
#[derive(Clone)]
pub struct TurnRelayManager {
    inner: Arc<Mutex<Option<LiveAllocation>>>,
    enabled: Arc<tokio::sync::watch::Sender<bool>>,
    allocation_changed: Arc<tokio::sync::watch::Sender<()>>,
    video_backpressure: Arc<AtomicU64>,
}

impl Default for TurnRelayManager {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            video_backpressure: Arc::default(),
            enabled: Arc::new(tokio::sync::watch::Sender::new(true)),
            allocation_changed: Arc::new(tokio::sync::watch::Sender::new(())),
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

    pub(crate) fn watch_allocation(&self) -> tokio::sync::watch::Receiver<()> {
        self.allocation_changed.subscribe()
    }

    pub(crate) fn advertised_allocation(&self) -> Option<(String, TurnIceCredentials)> {
        let g = self.inner.lock().unwrap();
        g.as_ref()
            .filter(|a| self.is_enabled() && a.is_live())
            .map(|a| (a.relayed_addr.to_string(), a.ice.clone()))
    }

    pub fn is_active(&self) -> bool {
        let g = self.inner.lock().unwrap();
        self.is_enabled() && g.as_ref().is_some_and(LiveAllocation::is_live)
    }

    pub fn active_relayed_addr(&self) -> Option<String> {
        let g = self.inner.lock().unwrap();
        g.as_ref()
            .filter(|a| self.is_enabled() && a.is_live())
            .map(|a| a.relayed_addr.to_string())
    }

    pub fn active_ice_credentials(&self) -> Option<TurnIceCredentials> {
        let g = self.inner.lock().unwrap();
        g.as_ref()
            .filter(|a| self.is_enabled() && a.is_live())
            .map(|a| a.ice.clone())
    }

    pub fn server_addr(&self) -> Option<SocketAddr> {
        self.inner.lock().unwrap().as_ref().map(|a| a.server_addr)
    }

    pub fn is_from_server(&self, raw_peer: SocketAddr, from_stream: bool) -> bool {
        let canon = canonical_socket_addr(raw_peer);
        self.inner
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|a| a.server_addr == canon && a.stream.is_some() == from_stream)
    }

    pub fn active_transport(&self) -> Option<&'static str> {
        self.inner.lock().unwrap().as_ref()
            .filter(|a| self.is_enabled() && a.is_live())
            .map(|a| a.transport)
    }

    fn active_stream(&self, server: SocketAddr) -> bool {
        self.inner.lock().unwrap().as_ref().is_some_and(|a| a.server_addr == server && a.stream.is_some())
    }

    pub(crate) fn try_send_stream(&self, server: SocketAddr, packet: &[u8], video: bool) -> Option<std::io::Result<usize>> {
        let guard = self.inner.lock().unwrap();
        let allocation = guard.as_ref().filter(|a| a.server_addr == server)?;
        let result = allocation.stream.as_ref()?.send(packet, video);
        if result.as_ref().is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock) {
            self.video_backpressure.fetch_add(1, Ordering::Relaxed);
        }
        Some(result)
    }

    pub(crate) fn video_backpressure(&self) -> u64 {
        self.video_backpressure.load(Ordering::Relaxed)
    }

    pub(crate) async fn send_relay(&self, socket: &DualUdpSocket, server: SocketAddr, packet: &[u8]) -> std::io::Result<usize> {
        self.send_relay_packet(socket, server, packet, false).await
    }

    pub(crate) async fn send_relay_packet(&self, socket: &DualUdpSocket, server: SocketAddr, packet: &[u8], video: bool) -> std::io::Result<usize> {
        match self.try_send_stream(server, packet, video) {
            Some(result) => result,
            None => send_normalized(socket, server, packet).await,
        }
    }

    pub fn update_nonce(&self, new_nonce: String) {
        if let Some(a) = self.inner.lock().unwrap().as_mut() {
            a.nonce = new_nonce;
        }
    }

    fn build_keepalive_packets(&self, refresh: bool) -> Vec<RelayPacket> {
        self.build_keepalive_packets_at(refresh, Instant::now())
    }

    fn build_keepalive_packets_at(&self, refresh: bool, now: Instant) -> Vec<RelayPacket> {
        let mut g = self.inner.lock().unwrap();
        let Some(a) = g.as_mut() else { return Vec::new() };
        let retries: Vec<_> = a.pending.iter_mut()
            .filter_map(|(&request, (tx, sent))| {
                if now.saturating_duration_since(*sent) < Duration::from_secs(2) {
                    return None;
                }
                *sent = now;
                Some((request, *tx))
            })
            .collect();
        let mut packets: Vec<_> = retries.into_iter()
            .map(|(request, tx)| a.request_packet(request, tx))
            .collect();
        let mut requests = Vec::new();
        requests.extend(a.permitted_ips.iter()
            .filter(|(_, confirmed)| now.saturating_duration_since(**confirmed) >= Duration::from_secs(180))
            .map(|(&ip, _)| RelayRequest::Permission(ip))
            .filter(|request| !a.pending.contains_key(request)));
        if now.saturating_duration_since(a.next_keepalive_bind) >= Duration::from_secs(420) {
            a.next_keepalive_bind = now;
            requests.extend(a.peer_to_chan.keys().copied().map(RelayRequest::Bind)
                .filter(|request| !a.pending.contains_key(request)));
        }
        let stream_refresh_due = a.stream.is_some()
            && now.saturating_duration_since(a.last_refresh_at) >= STREAM_REFRESH_INTERVAL;
        if (refresh || stream_refresh_due) && !a.pending.contains_key(&RelayRequest::Refresh) {
            a.last_refresh_at = now;
            requests.push(RelayRequest::Refresh);
        }
        packets.extend(requests.into_iter().map(|request| a.send_request(request)));
        packets
    }

    fn credentials_due(&self) -> bool {
        self.credentials_due_at(Instant::now())
    }

    fn credentials_due_at(&self, now: Instant) -> bool {
        self.inner.lock().unwrap().as_ref()
            .is_some_and(|a| now.duration_since(a.ice_issued_at) >= Duration::from_secs(36_000))
    }

    fn handle_response(&self, source: SocketAddr, message: TurnMessage) -> (bool, Vec<RelayPacket>) {
        let mut g = self.inner.lock().unwrap();
        let Some(a) = g.as_mut() else { return (false, Vec::new()) };
        if canonical_socket_addr(source) != a.server_addr {
            return (false, Vec::new());
        }
        let (tx_id, error_type) = match &message {
            TurnMessage::CreatePermissionSuccess { tx_id } => (tx_id, MSG_CREATE_PERM_ERR),
            TurnMessage::ChannelBindSuccess { tx_id } => (tx_id, MSG_CHANNEL_BIND_ERR),
            TurnMessage::RefreshSuccess { tx_id, .. } => (tx_id, MSG_REFRESH_ERR),
            TurnMessage::ErrorResponse { tx_id, msg_type, .. } => (tx_id, *msg_type),
            _ => return (false, Vec::new()),
        };
        let Some(request) = a.pending.iter().find_map(|(&request, (id, _))|
            (tx_id == id && request.error_type() == error_type).then_some(request))
        else { return (false, Vec::new()) };
        match (request, message) {
            (RelayRequest::Permission(ip), TurnMessage::CreatePermissionSuccess { .. }) => {
                a.permitted_ips.insert(ip, Instant::now());
            }
            (RelayRequest::Bind(peer), TurnMessage::ChannelBindSuccess { .. }) => {
                if let Some(channel) = a.peer_to_chan.get_mut(&peer) {
                    channel.1 = true;
                }
            }
            (RelayRequest::Refresh, TurnMessage::RefreshSuccess { lifetime_secs, .. }) => {
                let now = Instant::now();
                a.expires_at = now + Duration::from_secs(lifetime_secs as u64);
                a.last_refresh_at = now;
            }
            (_, TurnMessage::ErrorResponse { code: 438, nonce: Some(nonce), .. }) => {
                a.nonce = nonce;
                let pending: Vec<_> = a.pending.keys().copied().collect();
                return (false, pending.into_iter().map(|request| a.send_request(request)).collect());
            }
            (RelayRequest::Refresh, TurnMessage::ErrorResponse { code: 401 | 437, .. }) => {
                *g = None;
                self.allocation_changed.send_replace(());
                return (true, Vec::new());
            }
            (RelayRequest::Permission(ip), TurnMessage::ErrorResponse { code, reason, .. }) => {
                warn!("TURN CreatePermission failed for {ip} ({code} {reason}); preserving allocation");
            }
            (RelayRequest::Bind(peer), TurnMessage::ErrorResponse { code, reason, .. }) => {
                warn!("TURN ChannelBind failed for {peer} ({code} {reason}); preserving allocation");
                if code == 440 {
                    if let Some((ch, _)) = a.peer_to_chan.remove(&peer) {
                        a.chan_to_peer.remove(&ch);
                    }
                }
            }
            _ => {}
        }
        a.pending.remove(&request);
        (false, Vec::new())
    }

    pub fn clear(&self) {
        if self.inner.lock().unwrap().take().is_some() {
            self.allocation_changed.send_replace(());
        }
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
        self.install_with_transport(server_addr, relayed_addr, ice, realm, nonce, ha1, lifetime_secs, None, "TURN-UDP");
    }

    fn install_with_transport(
        &self, server_addr: SocketAddr, relayed_addr: SocketAddr, ice: TurnIceCredentials,
        realm: String, nonce: String, ha1: [u8; 16], lifetime_secs: u32,
        stream: Option<StreamSender>, transport: &'static str,
    ) {
        let mut g = self.inner.lock().unwrap();
        let now = Instant::now();
        *g = Some(LiveAllocation {
            server_addr: canonical_socket_addr(server_addr),
            relayed_addr: canonical_socket_addr(relayed_addr),
            ice,
            realm,
            nonce,
            ha1,
            expires_at: now + Duration::from_secs(lifetime_secs.max(60) as u64),
            last_refresh_at: now,
            next_channel: 0x4000,
            next_keepalive_bind: now,
            peer_to_chan: HashMap::new(),
            chan_to_peer: HashMap::new(),
            permitted_ips: HashMap::new(),
            pending: HashMap::new(),
            ice_issued_at: now,
            stream,
            transport,
        });
        self.allocation_changed.send_replace(());
    }

    fn permits_target(server_addr: SocketAddr, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            v4 => v4,
        };
        is_turn_relayable_ip(ip) || (server_addr.ip().is_loopback() && ip.is_loopback())
    }

    pub fn allows_relay_target(&self, peer_ip: IpAddr) -> bool {
        let g = self.inner.lock().unwrap();
        let Some(a) = g.as_ref().filter(|a| self.is_enabled() && a.is_live()) else {
            return false;
        };
        Self::permits_target(a.server_addr, peer_ip)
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
        if !Self::permits_target(a.server_addr, peer_ip) {
            return None;
        }
        if let Some(ts) = a.permitted_ips.get(&peer_ip) {
            if ts.elapsed() < Duration::from_secs(180) {
                return None;
            }
        }
        let request = RelayRequest::Permission(peer_ip);
        if a.pending.contains_key(&request) {
            return None;
        }
        Some(a.send_request(request))
    }

    /// Registers a peer discovered via TURN `DataIndication` and returns a `ChannelBind` request
    /// to upgrade it to 4-byte `ChannelData` framing.
    pub fn register_relayed_peer(&self, raw_peer: SocketAddr) -> Option<(SocketAddr, Vec<u8>)> {
        let peer_addr = canonical_socket_addr(raw_peer);
        let mut g = self.inner.lock().unwrap();
        let a = g.as_mut()?;
        if !Self::permits_target(a.server_addr, peer_addr.ip()) {
            return None;
        }
        let request = RelayRequest::Bind(peer_addr);
        if a.pending.contains_key(&request) {
            return None;
        }
        if !a.peer_to_chan.contains_key(&peer_addr) {
            let ch = a.next_channel;
            a.next_channel = if ch >= 0x7FFE { 0x4000 } else { ch + 1 };
            if let Some(previous) = a.chan_to_peer.insert(ch, peer_addr) {
                a.peer_to_chan.remove(&previous);
                a.pending.remove(&RelayRequest::Bind(previous));
            }
            a.peer_to_chan.insert(peer_addr, (ch, false));
        } else if a.peer_to_chan[&peer_addr].1 {
            return None;
        }
        Some(a.send_request(request))
    }

    #[cfg(test)]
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
        if !Self::permits_target(a.server_addr, peer_addr.ip()) {
            return None;
        }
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
        if turn_mgr.active_stream(server) {
            for _ in 0..2 {
                let Some((_, request)) = turn_mgr.build_refresh_packet(0) else { break };
                if !turn_mgr.try_send_stream(server, &request, false).is_some_and(|result| result.is_ok()) {
                    released = false;
                    break;
                }
                let tx_id = &request[8..20];
                let reply = async {
                    while let Some((source, message)) = replies.recv().await {
                        if source == server && matches!(&message,
                            TurnMessage::RefreshSuccess { tx_id: id, .. }
                            | TurnMessage::ErrorResponse { tx_id: id, msg_type: MSG_REFRESH_ERR, .. } if id == tx_id)
                        {
                            return Some(message);
                        }
                    }
                    None
                };
                let response = tokio::time::timeout(retry_timeout, reply).await.ok().flatten();
                released = response.as_ref().is_some_and(release_confirmed);
                match response {
                    Some(TurnMessage::ErrorResponse { code: 438, nonce: Some(nonce), .. }) => turn_mgr.update_nonce(nonce),
                    _ => break,
                }
            }
            turn_mgr.clear();
            return released;
        }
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

async fn read_stream_frame(input: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let mut header = [0; 8];
    input.read_exact(&mut header[..4]).await?;
    let header_len = if header[0] & 0xc0 == 0 { 8 } else { 4 };
    input.read_exact(&mut header[4..header_len]).await?;
    let (length, padded) = turn_tcp_frame_extent(&header[..header_len])?
        .context("incomplete TURN frame header")?;
    let mut frame = vec![0; padded];
    frame[..header_len].copy_from_slice(&header[..header_len]);
    input.read_exact(&mut frame[header_len..]).await?;
    frame.truncate(length);
    Ok(frame)
}

async fn write_stream_frame(output: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> Result<()> {
    let frame = encode_turn_tcp_frame(packet);
    let mut remaining = frame.as_slice();
    while !remaining.is_empty() {
        let written = tokio::time::timeout(STREAM_WRITE_STALL, output.write(remaining))
            .await.context("TURN stream write stalled")??;
        anyhow::ensure!(written != 0, "TURN stream stopped accepting bytes");
        remaining = &remaining[written..];
    }
    tokio::time::timeout(STREAM_WRITE_STALL, output.flush())
        .await.context("TURN stream flush stalled")??;
    Ok(())
}

async fn allocate_async_stream(
    io: &mut Box<dyn TurnStream>, ice: &TurnIceCredentials,
) -> Result<(SocketAddr, u32, String, String, [u8; 16])> {
    let mut realm = String::new();
    let mut nonce = String::new();
    let mut ha1 = [0; 16];
    for _ in 0..4 {
        let tx = new_tx_id();
        let auth = TurnAuthContext { username: &ice.username, realm: &realm, nonce: &nonce, ha1_key: &ha1 };
        let packet = build_allocate_request(&tx, 600, (!nonce.is_empty()).then_some(&auth));
        let response = tokio::time::timeout(Duration::from_millis(2500), async {
            write_stream_frame(io, &packet).await?;
            loop {
                match parse_turn_message(&read_stream_frame(io).await?) {
                    Some(msg @ TurnMessage::AllocateSuccess { tx_id, .. }) if tx_id == tx => break Ok::<_, anyhow::Error>(msg),
                    Some(msg @ TurnMessage::ErrorResponse { tx_id, msg_type: MSG_ALLOCATE_ERR, .. }) if tx_id == tx => break Ok(msg),
                    _ => {}
                }
            }
        }).await.context("stream TURN Allocate timed out")??;
        match response {
            TurnMessage::AllocateSuccess { relayed_addr, lifetime_secs, .. } => {
                return Ok((relayed_addr, lifetime_secs, realm, nonce, ha1));
            }
            TurnMessage::ErrorResponse { code: 401 | 438, realm: new_realm, nonce: Some(new_nonce), .. } => {
                if let Some(new_realm) = new_realm {
                    realm = new_realm;
                }
                anyhow::ensure!(!realm.is_empty(), "TURN challenge missing realm");
                nonce = new_nonce;
                ha1 = compute_turn_ha1(&ice.username, &realm, &ice.credential);
            }
            msg => return Err(anyhow!("stream TURN Allocate failed: {msg:?}")),
        }
    }
    Err(anyhow!("stream TURN authentication retry limit reached"))
}

async fn run_turn_stream(
    io: impl TurnStream + 'static, server: SocketAddr, frames: StreamFrames,
    mut high_rx: mpsc::UnboundedReceiver<Vec<u8>>, mut video_rx: mpsc::Receiver<Vec<u8>>,
) -> Result<()> {
    let (mut input, mut output) = tokio::io::split(io);
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        loop {
            let packet = read_stream_frame(&mut input).await?;
            if frames.send((server, packet)).await.is_err() {
                return Ok(());
            }
        }
    });
    tasks.spawn(async move {
        loop {
            let packet = tokio::select! {
                biased;
                packet = high_rx.recv() => packet,
                packet = video_rx.recv() => packet,
            };
            let Some(packet) = packet else { return Ok(()); };
            write_stream_frame(&mut output, &packet).await?;
        }
    });
    // EOF or a stalled writer invalidates both halves of this allocation.
    let result = tasks.join_next().await.context("TURN stream tasks missing")?;
    tasks.shutdown().await;
    result?
}

async fn install_cloudflare_stream(
    mut ice: TurnIceCredentials, manager: &TurnRelayManager, frames: StreamFrames,
) -> Result<()> {
    let (host, _) = parse_turn_udp_host_port(&ice.turn_url)?;
    let mut last_error = anyhow!("no TURN stream endpoint");
    for (port, tls, transport) in [(443, true, "TURN-TLS443"), (3478, false, "TURN-TCP3478")] {
        let attempt = async {
            let tcp = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect((host.as_str(), port))).await??;
            tcp.set_nodelay(true)?;
            let keepalive = socket2::TcpKeepalive::new()
                .with_time(Duration::from_secs(30))
                .with_interval(Duration::from_secs(10));
            let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&keepalive);
            let server = canonical_socket_addr(tcp.peer_addr()?);
            let mut io: Box<dyn TurnStream> = if tls {
                let connector = tokio_native_tls::TlsConnector::from(native_tls::TlsConnector::new()?);
                Box::new(tokio::time::timeout(Duration::from_secs(3), connector.connect(&host, tcp)).await??)
            } else {
                Box::new(tcp)
            };
            let allocation = allocate_async_stream(&mut io, &ice).await?;
            Ok::<_, anyhow::Error>((server, io, allocation))
        }.await;
        let (server, io, (relayed, lifetime, realm, nonce, ha1)) = match attempt {
            Ok(allocation) => allocation,
            Err(error) => {
                warn!("BYOR {transport} attempt failed: {error:#}");
                last_error = error;
                continue;
            }
        };
        anyhow::ensure!(manager.is_enabled(), "TURN relay disabled");
        let scheme = if tls { "turns" } else { "turn" };
        ice.turn_url = format!("{scheme}:{host}:{port}?transport=tcp");
        let (high_tx, high_rx) = mpsc::unbounded_channel();
        let (video_tx, video_rx) = mpsc::channel(STREAM_VIDEO_CAPACITY);
        manager.install_with_transport(server, relayed, ice, realm, nonce, ha1, lifetime,
            Some(StreamSender { high_tx, video_tx }), transport);
        tokio::spawn(async move {
            if let Err(error) = run_turn_stream(io, server, frames, high_rx, video_rx).await {
                warn!("BYOR {transport} stream ended: {error:#}");
            }
        });
        info!("BYOR TURN relay ONLINE via {transport} {server} -> relayed={relayed}");
        return Ok(());
    }
    Err(last_error)
}

const UDP_FAILURE_MEMORY: Duration = Duration::from_secs(30 * 60);

fn prefer_tls_turn(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|until| now < until)
}

fn remember_tls_after_437(until: &mut Option<Instant>, now: Instant, stream_installed: bool) {
    if stream_installed {
        *until = Some(now + UDP_FAILURE_MEMORY);
    }
}

enum StreamFallbackOutcome {
    Installed,
    Unavailable,
    RelayChanged,
    Shutdown(Option<std::sync::mpsc::Sender<bool>>),
}

#[allow(clippy::too_many_arguments)]
async fn try_cloudflare_stream_fallback(
    ice: TurnIceCredentials,
    turn_mgr: &TurnRelayManager,
    stream_frames: &StreamFrames,
    shutdown_rx: &mut tokio::sync::mpsc::Receiver<std::sync::mpsc::Sender<bool>>,
    relay_enabled: &mut tokio::sync::watch::Receiver<bool>,
    prefer_tls_turn_until: &mut Option<Instant>,
    refresh_timer: &mut tokio::time::Interval,
    remember_tls: bool,
    reason: &str,
) -> StreamFallbackOutcome {
    let fallback = tokio::select! {
        request = shutdown_rx.recv() => return StreamFallbackOutcome::Shutdown(request),
        _ = relay_enabled.changed() => return StreamFallbackOutcome::RelayChanged,
        result = install_cloudflare_stream(ice, turn_mgr, stream_frames.clone()) => result,
    };
    match fallback {
        Ok(()) => {
            remember_tls_after_437(prefer_tls_turn_until, Instant::now(), remember_tls);
            refresh_timer.reset();
            StreamFallbackOutcome::Installed
        }
        Err(error) => {
            warn!("BYOR TURN stream fallback ({reason}) unavailable: {error:#}");
            StreamFallbackOutcome::Unavailable
        }
    }
}

/// Spawns the shared-socket BYOR TURN lifecycle manager:
/// Watches `HostStateStore` settings (`turn_mode`), mints Cloudflare credentials or loads custom `coturn`,
/// performs RFC 5766 `Allocate` on the shared `:47990` UDP socket, and keeps the relay alive via `Refresh`.
pub(crate) fn spawn_turn_relay_daemon(
    store: crate::state::HostStateStore,
    udp_socket: Arc<DualUdpSocket>,
    turn_mgr: TurnRelayManager,
    mut turn_ctrl_rx: TurnResponses,
    stream_frames: StreamFrames,
) -> tokio::sync::mpsc::Sender<std::sync::mpsc::Sender<bool>> {
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<std::sync::mpsc::Sender<bool>>(1);
    tokio::spawn(async move {
        let mut relay_enabled = turn_mgr.watch_enabled();
        let mut last_cfg_fingerprint = String::new();
        let mut refresh_timer = tokio::time::interval(Duration::from_secs(220));
        refresh_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        refresh_timer.reset();
        let mut next_attempt = Instant::now();
        let mut allocation_conflict = None;
        let mut prefer_tls_turn_until = None;
        let conflict_backoff = Duration::from_secs(120);
        let allocate_timeout = Duration::from_millis(2500);

        let mut maintenance = tokio::time::interval(Duration::from_secs(2));
        maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let shutdown = 'relay: loop {
            let refresh = tokio::select! {
                biased;
                request = shutdown_rx.recv() => break request,
                _ = relay_enabled.changed() => false,
                _ = refresh_timer.tick() => true,
                _ = maintenance.tick() => false,
                response = turn_ctrl_rx.recv(), if !turn_ctrl_rx.is_closed() => {
                    if let Some((source, message)) = response {
                        let (invalidated, retry) = turn_mgr.handle_response(source, message);
                        for (server, packet) in retry {
                            let _ = turn_mgr.send_relay(&udp_socket, server, &packet).await;
                        }
                        if !invalidated {
                            continue;
                        }
                        next_attempt = Instant::now();
                        allocation_conflict = None;
                    }
                    false
                }
            };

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
                prefer_tls_turn_until = None;
                release_live_allocation(&udp_socket, &turn_mgr, &mut turn_ctrl_rx).await;
                next_attempt = Instant::now();
            }

            if matches!(spec, TurnProviderSpec::Off) {
                while turn_ctrl_rx.try_recv().is_ok() {}
                continue;
            }

            if matches!(spec, TurnProviderSpec::Cloudflare { .. }) && turn_mgr.credentials_due() {
                if matches!(turn_mgr.active_transport(), Some("TURN-TLS443" | "TURN-TCP3478")) {
                    prefer_tls_turn_until = Some(Instant::now() + UDP_FAILURE_MEMORY);
                }
                release_live_allocation(&udp_socket, &turn_mgr, &mut turn_ctrl_rx).await;
                next_attempt = Instant::now();
            }

            if turn_mgr.is_active() {
                for (server, packet) in turn_mgr.build_keepalive_packets(refresh) {
                    let _ = turn_mgr.send_relay(&udp_socket, server, &packet).await;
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

            if matches!(spec, TurnProviderSpec::Cloudflare { .. })
                && prefer_tls_turn(prefer_tls_turn_until, Instant::now())
            {
                match try_cloudflare_stream_fallback(
                    ice,
                    &turn_mgr,
                    &stream_frames,
                    &mut shutdown_rx,
                    &mut relay_enabled,
                    &mut prefer_tls_turn_until,
                    &mut refresh_timer,
                    false,
                    "prefer_tls",
                )
                .await
                {
                    StreamFallbackOutcome::Shutdown(req) => break 'relay req,
                    StreamFallbackOutcome::RelayChanged => continue 'relay,
                    StreamFallbackOutcome::Installed | StreamFallbackOutcome::Unavailable => continue,
                }
            }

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
                failure => {
                    warn!("BYOR TURN-UDP Allocate step 1 failed ({server_addr})");
                    if matches!(spec, TurnProviderSpec::Cloudflare { .. }) {
                        if matches!(failure, Ok(None)) {
                            prefer_tls_turn_until = Some(Instant::now() + UDP_FAILURE_MEMORY);
                        }
                        match try_cloudflare_stream_fallback(
                            ice,
                            &turn_mgr,
                            &stream_frames,
                            &mut shutdown_rx,
                            &mut relay_enabled,
                            &mut prefer_tls_turn_until,
                            &mut refresh_timer,
                            false,
                            "udp_step1_timeout",
                        )
                        .await
                        {
                            StreamFallbackOutcome::Shutdown(req) => break 'relay req,
                            StreamFallbackOutcome::RelayChanged => continue 'relay,
                            StreamFallbackOutcome::Installed | StreamFallbackOutcome::Unavailable => {}
                        }
                    }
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
                    refresh_timer.reset();
                    info!("BYOR TURN-UDP relay online (unauth): {relayed_addr}");
                    continue;
                }
                TurnMessage::ErrorResponse {
                    code: 401,
                    realm: Some(r),
                    nonce: Some(n),
                    ..
                } => (r, n),
                TurnMessage::ErrorResponse { code: 437, .. } => {
                    warn!("TURN Allocate conflict (437) on shared UDP port; trying stream fallback");
                    if matches!(spec, TurnProviderSpec::Cloudflare { .. }) {
                        match try_cloudflare_stream_fallback(
                            ice,
                            &turn_mgr,
                            &stream_frames,
                            &mut shutdown_rx,
                            &mut relay_enabled,
                            &mut prefer_tls_turn_until,
                            &mut refresh_timer,
                            true,
                            "437_step1",
                        )
                        .await
                        {
                            StreamFallbackOutcome::Shutdown(req) => break 'relay req,
                            StreamFallbackOutcome::RelayChanged => continue 'relay,
                            StreamFallbackOutcome::Installed => continue,
                            StreamFallbackOutcome::Unavailable => {}
                        }
                    }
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
                    refresh_timer.reset();
                    info!(
                        "BYOR TURN relay ONLINE via TURN-UDP {server_addr} -> relayed={relayed_addr} (lifetime={lifetime_secs}s)"
                    );
                }
                Ok(Some(TurnMessage::ErrorResponse { code: 437, .. })) => {
                    warn!("TURN Allocate auth conflict (437) on shared UDP port; trying stream fallback");
                    if matches!(spec, TurnProviderSpec::Cloudflare { .. }) {
                        match try_cloudflare_stream_fallback(
                            ice,
                            &turn_mgr,
                            &stream_frames,
                            &mut shutdown_rx,
                            &mut relay_enabled,
                            &mut prefer_tls_turn_until,
                            &mut refresh_timer,
                            true,
                            "437_auth",
                        )
                        .await
                        {
                            StreamFallbackOutcome::Shutdown(req) => break 'relay req,
                            StreamFallbackOutcome::RelayChanged => continue 'relay,
                            StreamFallbackOutcome::Installed => {}
                            StreamFallbackOutcome::Unavailable => {
                                next_attempt = Instant::now() + conflict_backoff;
                                allocation_conflict = Some((server_addr, next_attempt));
                            }
                        }
                    } else {
                        next_attempt = Instant::now() + conflict_backoff;
                        allocation_conflict = Some((server_addr, next_attempt));
                    }
                }
                Ok(Some(TurnMessage::ErrorResponse { code, .. })) => {
                    warn!("BYOR TURN Allocate auth failed ({code})");
                }
                failure => {
                    warn!("BYOR TURN Allocate auth timed out ({server_addr})");
                    // The request may have succeeded even though its response was lost.
                    let refresh = build_refresh_request(&new_tx_id(), 0, &auth);
                    let _ = exchange_turn_request(
                        &udp_socket, server_addr, &refresh, &mut turn_ctrl_rx, Duration::from_millis(800),
                    ).await;
                    if matches!(spec, TurnProviderSpec::Cloudflare { .. }) {
                        if matches!(failure, Ok(None)) {
                            prefer_tls_turn_until = Some(Instant::now() + UDP_FAILURE_MEMORY);
                        }
                        match try_cloudflare_stream_fallback(
                            ice,
                            &turn_mgr,
                            &stream_frames,
                            &mut shutdown_rx,
                            &mut relay_enabled,
                            &mut prefer_tls_turn_until,
                            &mut refresh_timer,
                            false,
                            "udp_auth_timeout",
                        )
                        .await
                        {
                            StreamFallbackOutcome::Shutdown(req) => break 'relay req,
                            StreamFallbackOutcome::RelayChanged => continue 'relay,
                            StreamFallbackOutcome::Installed | StreamFallbackOutcome::Unavailable => {}
                        }
                    }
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
    async fn udp_timeout_then_tcp_allocation_permission_and_channel_data() -> Result<()> {
        exercise_stream_fallback(false).await
    }

    #[tokio::test]
    async fn udp_timeout_then_tls_allocation_permission_and_channel_data() -> Result<()> {
        exercise_stream_fallback(true).await
    }

    async fn exercise_stream_fallback(tls: bool) -> Result<()> {
        use base64::Engine;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        trait TestStream: Read + Write {}
        impl<T: Read + Write> TestStream for T {}
        fn der(fixture: &str) -> Result<Vec<u8>> {
            Ok(base64::engine::general_purpose::STANDARD.decode(fixture.trim())?)
        }

        let root = der(include_str!("../../lumadesk-proto/src/turn/fixtures/root.der.b64"))?;
        let leaf = der(include_str!("../../lumadesk-proto/src/turn/fixtures/leaf.der.b64"))?;
        let key = der(include_str!("../../lumadesk-proto/src/turn/fixtures/leaf-pkcs8.der.b64"))?;

        // Bind the two transports to the same port and deliberately leave the UDP side silent.
        let tcp = TcpListener::bind("127.0.0.1:0")?;
        let server = tcp.local_addr()?;
        let _silent = UdpSocket::bind(server).await?;
        let udp = DualUdpSocket::from_v4(Arc::new(UdpSocket::bind("127.0.0.1:0").await?));
        let (_reply_tx, mut replies) = tokio::sync::mpsc::channel(1);
        let allocate = build_allocate_request(&new_tx_id(), 600, None);
        assert!(exchange_turn_request(&udp, server, &allocate, &mut replies, Duration::from_millis(40)).await?.is_none());

        let fixture = std::thread::spawn(move || -> Result<()> {
            let (tcp, _) = tcp.accept()?;
            tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut stream: Box<dyn TestStream> = if tls {
                let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(
                    vec![leaf.into()], rustls::pki_types::PrivatePkcs8KeyDer::from(key).into(),
                )?;
                Box::new(rustls::StreamOwned::new(rustls::ServerConnection::new(Arc::new(config))?, tcp))
            } else {
                Box::new(tcp)
            };
            fn read_frame(stream: &mut dyn TestStream) -> Result<Vec<u8>> {
                let mut header = [0; 4];
                stream.read_exact(&mut header)?;
                let length = u16::from_be_bytes([header[2], header[3]]) as usize;
                let prefix = if header[0] & 0xc0 == 0 { 20 } else { 4 };
                let mut frame = vec![0; prefix + length.next_multiple_of(4)];
                frame[..4].copy_from_slice(&header);
                stream.read_exact(&mut frame[4..])?;
                frame.truncate(prefix + length);
                Ok(frame)
            }

            let request = read_frame(&mut stream)?;
            let id: [u8; 12] = request[8..20].try_into()?;
            assert_eq!(request, build_allocate_request(&id, 600, None));
            // ERROR-CODE 401, REALM "test", NONCE "abcd".
            let mut reply = build_allocate_request(&id, 600, None);
            reply.truncate(20);
            reply[..4].copy_from_slice(&[1, 0x13, 0, 24]);
            reply.extend_from_slice(&[0, 9, 0, 4, 0, 0, 4, 1, 0, 0x14, 0, 4, b't', b'e', b's', b't', 0, 0x15, 0, 4, b'a', b'b', b'c', b'd']);
            stream.write_all(&reply)?;

            let request = read_frame(&mut stream)?;
            let id: [u8; 12] = request[8..20].try_into()?;
            let ha1 = compute_turn_ha1("local", "test", "password");
            let auth = TurnAuthContext { username: "local", realm: "test", nonce: "abcd", ha1_key: &ha1 };
            assert_eq!(request, build_allocate_request(&id, 600, Some(&auth)));

            let mut reply = request[..20].to_vec();
            reply[..4].copy_from_slice(&[1, 3, 0, 20]);
            reply.extend_from_slice(&[0, 0x16, 0, 8, 0, 1]);
            reply.extend_from_slice(&(50000u16 ^ 0x2112).to_be_bytes());
            reply.extend_from_slice(&(0x7f000001u32 ^ STUN_MAGIC_COOKIE).to_be_bytes());
            reply.extend_from_slice(&[0, 0x0d, 0, 4, 0, 0, 2, 88]);
            stream.write_all(&reply)?;

            let request = read_frame(&mut stream)?;
            let id: [u8; 12] = request[8..20].try_into()?;
            assert_eq!(request, build_create_permission_request(&id, "127.0.0.1".parse()?, &auth));
            let mut reply = request[..20].to_vec();
            reply[..4].copy_from_slice(&[1, 8, 0, 0]);
            stream.write_all(&reply)?;

            let request = read_frame(&mut stream)?;
            let id: [u8; 12] = request[8..20].try_into()?;
            assert_eq!(request, build_channel_bind_request(&id, 0x4000, "127.0.0.1:50000".parse()?, &auth));
            let mut reply = request[..20].to_vec();
            reply[..4].copy_from_slice(&[1, 9, 0, 0]);
            stream.write_all(&reply)?;

            for i in 0..128 {
                let payload = vec![i; 1101];
                let frame = read_frame(&mut stream)?;
                assert_eq!(parse_channel_data(&frame), Some((0x4000, payload.as_slice())));
                if i == 0 {
                    std::thread::sleep(Duration::from_millis(350));
                }
                stream.write_all(&encode_turn_tcp_frame(&frame))?;
            }
            Ok(())
        });
        let client = async {
            let ice = TurnIceCredentials { turn_url: String::new(), username: "local".into(), credential: "password".into() };
            let tcp = TcpStream::connect(server).await?;
            tcp.set_nodelay(true)?;
            let mut socket: Box<dyn TurnStream> = if tls {
                let connector = native_tls::TlsConnector::builder()
                    .add_root_certificate(native_tls::Certificate::from_der(&root)?)
                    .build()?;
                Box::new(tokio_native_tls::TlsConnector::from(connector).connect("localhost", tcp).await?)
            } else {
                Box::new(tcp)
            };
            let (relayed, _, realm, nonce, ha1) = allocate_async_stream(&mut socket, &ice).await?;
            assert_eq!(relayed, "127.0.0.1:50000".parse()?);
            let auth = TurnAuthContext { username: &ice.username, realm: &realm, nonce: &nonce, ha1_key: &ha1 };
            let tx = new_tx_id();
            write_stream_frame(&mut socket, &build_create_permission_request(&tx, relayed.ip(), &auth)).await?;
            let reply = read_stream_frame(&mut socket).await?;
            assert!(matches!(parse_turn_message(&reply), Some(TurnMessage::CreatePermissionSuccess { tx_id }) if tx_id == tx));
            let tx = new_tx_id();
            write_stream_frame(&mut socket, &build_channel_bind_request(&tx, 0x4000, relayed, &auth)).await?;
            let reply = read_stream_frame(&mut socket).await?;
            assert!(matches!(parse_turn_message(&reply), Some(TurnMessage::ChannelBindSuccess { tx_id }) if tx_id == tx));

            let (high_tx, high_rx) = mpsc::unbounded_channel();
            let (_video_tx, video_rx) = mpsc::channel(1);
            let (frames, mut incoming) = mpsc::channel(1);
            let relay = tokio::spawn(run_turn_stream(socket, server, frames, high_rx, video_rx));
            for i in 0..128 {
                high_tx.send(wrap_channel_data(0x4000, &vec![i; 1101]))?;
            }
            for i in 0..128 {
                let (_, frame) = incoming.recv().await.context("relay closed")?;
                assert_eq!(parse_channel_data(&frame), Some((0x4000, vec![i; 1101].as_slice())));
            }
            relay.abort();
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(8), client).await??;
        fixture.join().unwrap()?;
        Ok(())
    }

    #[tokio::test]
    async fn saturated_video_queue_delivers_priority_frames_and_reads_during_write_stall() -> Result<()> {
        use lumadesk_proto::media::{build_plain_udp_packet, UdpChannel};

        let (relay, peer) = tokio::io::duplex(32);
        let (mut peer_read, mut peer_write) = tokio::io::split(peer);
        let (high_tx, high_rx) = mpsc::unbounded_channel();
        let (video_tx, video_rx) = mpsc::channel(1);
        let sender = StreamSender { high_tx, video_tx };
        let video = wrap_channel_data(0x4000, &[7; 128]);
        sender.send(&video, true)?;
        assert_eq!(sender.send(&video, true).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        let mut priority = Vec::new();
        for seq in 0..64 {
            let channel = if seq % 2 == 0 { UdpChannel::UdpPong } else { UdpChannel::ReliableControl };
            let frame = wrap_channel_data(0x4000, &build_plain_udp_packet(1, channel, seq, &[0; 32]));
            sender.send(&frame, false)?;
            priority.push(frame);
        }
        let (frames, mut incoming) = mpsc::channel(1);
        let server = "127.0.0.1:443".parse()?;
        let task = tokio::spawn(run_turn_stream(relay, server, frames, high_rx, video_rx));
        tokio::time::timeout(Duration::from_secs(5), async {
            // No peer reads occur for longer than the old 250 ms write deadline.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let probe = wrap_channel_data(0x4000, b"inbound");
            write_stream_frame(&mut peer_write, &probe).await?;
            assert_eq!(incoming.recv().await, Some((server, probe)));
            for frame in priority {
                assert_eq!(read_stream_frame(&mut peer_read).await?, frame);
            }
            assert_eq!(read_stream_frame(&mut peer_read).await?, video);
            Ok::<_, anyhow::Error>(())
        }).await??;
        drop(sender);
        task.await??;
        Ok(())
    }

    #[test]
    fn udp_timeout_preference_bypasses_udp_until_memory_expires() {
        let now = Instant::now();
        let until = now + UDP_FAILURE_MEMORY;
        assert!(!prefer_tls_turn(None, now));
        assert!(prefer_tls_turn(Some(until), now + Duration::from_secs(15)));
        assert!(!prefer_tls_turn(Some(until), until));
    }

    fn live_relay() -> (TurnRelayManager, SocketAddr) {
        let manager = TurnRelayManager::new();
        let server = "127.0.0.1:3478".parse().unwrap();
        manager.install_allocation(
            server,
            "127.0.0.1:50000".parse().unwrap(),
            TurnIceCredentials {
                turn_url: "turn:localhost:3478".into(),
                username: "test".into(),
                credential: "secret".into(),
            },
            "realm".into(),
            "old-nonce".into(),
            [0; 16],
            600,
        );
        (manager, server)
    }

    #[test]
    fn stale_nonce_reissues_pending_permission_and_bind() {
        let (manager, server) = live_relay();
        let peer: SocketAddr = "192.0.2.1:1234".parse().unwrap();
        let other: SocketAddr = "192.0.2.2:1234".parse().unwrap();
        let (_, permission) = manager.build_permission_packet(peer.ip()).unwrap();
        manager.register_relayed_peer(peer).unwrap();
        manager.register_relayed_peer(other).unwrap();
        assert!(manager.inner.lock().unwrap().as_ref().unwrap().permitted_ips.is_empty());

        let tx_id = permission[8..20].try_into().unwrap();
        let (invalidated, retry) = manager.handle_response(server, TurnMessage::ErrorResponse {
            msg_type: MSG_CREATE_PERM_ERR,
            tx_id,
            code: 438,
            reason: String::new(),
            realm: None,
            nonce: Some("new-nonce".into()),
        });
        assert!(!invalidated);
        assert_eq!(retry.len(), 3);
        assert!(retry.iter().all(|(_, packet)| packet.windows(9).any(|bytes| bytes == b"new-nonce")));

        manager.handle_response(server, TurnMessage::CreatePermissionSuccess { tx_id });
        let (permission_tx, bind_tx) = {
            let state = manager.inner.lock().unwrap();
            let allocation = state.as_ref().unwrap();
            assert!(allocation.permitted_ips.is_empty());
            (allocation.pending[&RelayRequest::Permission(peer.ip())].0,
             allocation.pending[&RelayRequest::Bind(peer)].0)
        };
        manager.handle_response(server, TurnMessage::CreatePermissionSuccess { tx_id: permission_tx });
        manager.handle_response(server, TurnMessage::ChannelBindSuccess { tx_id: bind_tx });
        let state = manager.inner.lock().unwrap();
        let allocation = state.as_ref().unwrap();
        assert!(allocation.permitted_ips.contains_key(&peer.ip()));
        assert!(allocation.peer_to_chan[&peer].1);
        assert!(!allocation.peer_to_chan[&other].1);
    }

    #[test]
    fn unauthorized_transaction_invalidates_credentials_for_immediate_reallocation() {
        let (manager, server) = live_relay();
        assert!(!manager.credentials_due());
        assert!(manager.credentials_due_at(Instant::now() + Duration::from_secs(36_001)));

        let (_, packet) = manager.build_keepalive_packets(true).pop().unwrap();
        let response = TurnMessage::ErrorResponse {
            msg_type: MSG_REFRESH_ERR,
            tx_id: packet[8..20].try_into().unwrap(),
            code: 401,
            reason: String::new(),
            realm: None,
            nonce: None,
        };
        assert!(manager.handle_response(server, response).0);
        assert!(!manager.is_active());
        assert!(manager.active_ice_credentials().is_none());
    }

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

    #[test]
    fn turn_filters_private_loopback_link_local_and_ipv6_targets() {
        let manager = TurnRelayManager::new();
        let server = "162.159.0.1:443".parse().unwrap();
        manager.install_allocation(
            server,
            "198.51.100.10:50000".parse().unwrap(),
            TurnIceCredentials {
                turn_url: "turns:turn.cloudflare.com:443?transport=tcp".into(),
                username: "test".into(),
                credential: "secret".into(),
            },
            "realm".into(),
            "nonce".into(),
            [0; 16],
            600,
        );
        for blocked in [
            "10.0.0.5:47990",
            "172.16.0.5:47990",
            "192.168.1.50:47990",
            "127.0.0.1:47990",
            "169.254.1.2:47990",
            "[fe80::1]:47990",
            "[fd00::1]:47990",
            "[2001:db8::1]:47990",
        ] {
            let addr: SocketAddr = blocked.parse().unwrap();
            assert!(!manager.allows_relay_target(addr.ip()), "must reject {blocked}");
            assert!(manager.build_permission_packet(addr.ip()).is_none());
            assert!(manager.register_relayed_peer(addr).is_none());
            assert!(manager.wrap_outbound_if_relayed(addr, b"data").is_none());
        }
        let public_peer: SocketAddr = "203.0.113.5:47990".parse().unwrap();
        assert!(manager.allows_relay_target(public_peer.ip()));
        assert!(manager.build_permission_packet(public_peer.ip()).is_some());
        assert!(manager.register_relayed_peer(public_peer).is_some());
        assert!(manager.wrap_outbound_if_relayed(public_peer, b"data").is_some());
    }

    #[test]
    fn single_target_permission_or_bind_error_preserves_main_allocation() {
        let (manager, server) = live_relay();
        let peer: SocketAddr = "203.0.113.20:47990".parse().unwrap();
        let other: SocketAddr = "203.0.113.21:47990".parse().unwrap();

        let (_, perm_pkt) = manager.build_permission_packet(peer.ip()).unwrap();
        let perm_tx: [u8; 12] = perm_pkt[8..20].try_into().unwrap();
        let (invalidated, retry) = manager.handle_response(
            server,
            TurnMessage::ErrorResponse {
                msg_type: MSG_CREATE_PERM_ERR,
                tx_id: perm_tx,
                code: 403,
                reason: "rejected".into(),
                realm: None,
                nonce: None,
            },
        );
        assert!(!invalidated, "CreatePermission 403 must not destroy allocation");
        assert!(retry.is_empty());
        assert!(manager.is_active());

        for code in [440, 437, 401] {
            let (_, retry_pkt) = manager.build_permission_packet(other.ip()).unwrap();
            let tx_id: [u8; 12] = retry_pkt[8..20].try_into().unwrap();
            let (invalidated, retry) = manager.handle_response(
                server,
                TurnMessage::ErrorResponse {
                    msg_type: MSG_CREATE_PERM_ERR,
                    tx_id,
                    code,
                    reason: "rejected".into(),
                    realm: None,
                    nonce: None,
                },
            );
            assert!(!invalidated, "CreatePermission {code} must not destroy allocation");
            assert!(retry.is_empty());
            assert!(manager.is_active());
        }
        {
            let guard = manager.inner.lock().unwrap();
            let alloc = guard.as_ref().unwrap();
            assert!(!alloc.pending.contains_key(&RelayRequest::Permission(peer.ip())));
            assert!(!alloc.pending.contains_key(&RelayRequest::Permission(other.ip())));
        }

        for code in [403, 440, 437] {
            let (_, bind_pkt) = manager.register_relayed_peer(peer).unwrap();
            let bind_tx: [u8; 12] = bind_pkt[8..20].try_into().unwrap();
            let (invalidated, _) = manager.handle_response(
                server,
                TurnMessage::ErrorResponse {
                    msg_type: MSG_CHANNEL_BIND_ERR,
                    tx_id: bind_tx,
                    code,
                    reason: "rejected".into(),
                    realm: None,
                    nonce: None,
                },
            );
            assert!(!invalidated, "ChannelBind {code} must not destroy allocation");
            assert!(manager.is_active());
            let guard = manager.inner.lock().unwrap();
            assert!(!guard.as_ref().unwrap().pending.contains_key(&RelayRequest::Bind(peer)));
        }
    }

    #[test]
    fn udp_437_fallback_remembers_prefer_tls_turn_until() {
        let now = Instant::now();
        let mut until = None;
        remember_tls_after_437(&mut until, now, false);
        assert!(!prefer_tls_turn(until, now + Duration::from_secs(1)));

        remember_tls_after_437(&mut until, now, true);
        assert!(prefer_tls_turn(until, now + Duration::from_secs(2)));
        assert!(prefer_tls_turn(until, now + Duration::from_secs(29 * 60)));
        assert!(!prefer_tls_turn(until, now + UDP_FAILURE_MEMORY));
    }

    #[test]
    fn stream_allocation_emits_keepalive_refresh_at_90_seconds() {
        let manager = TurnRelayManager::new();
        let server = "162.159.0.1:443".parse().unwrap();
        let (high_tx, _high_rx) = mpsc::unbounded_channel();
        let (video_tx, _video_rx) = mpsc::channel(1);
        manager.install_with_transport(
            server,
            "198.51.100.10:50000".parse().unwrap(),
            TurnIceCredentials {
                turn_url: "turns:turn.cloudflare.com:443?transport=tcp".into(),
                username: "test".into(),
                credential: "secret".into(),
            },
            "realm".into(),
            "nonce".into(),
            [0; 16],
            600,
            Some(StreamSender { high_tx, video_tx }),
            "TURN-TLS443",
        );
        let start = manager.inner.lock().unwrap().as_ref().unwrap().last_refresh_at;
        assert!(manager.build_keepalive_packets_at(false, start + Duration::from_secs(89)).is_empty());
        let packets = manager.build_keepalive_packets_at(false, start + Duration::from_secs(90));
        assert_eq!(packets.len(), 1);
        assert_eq!(&packets[0].1[..2], &MSG_REFRESH_REQ.to_be_bytes());
    }
}
