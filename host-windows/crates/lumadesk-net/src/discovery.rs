use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use lumadesk_capture::enumerate_displays;
use lumadesk_proto::control::DiscoveryAnnouncement;
use lumadesk_proto::{DEFAULT_DISCOVERY_PORT, DISCOVERY_MAGIC, PROTOCOL_VERSION};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use tokio::net::UdpSocket as TokioUdpSocket;
use tracing::{debug, info, warn};

use crate::state::{HostStateStore, NetworkHealth};

#[derive(Debug, Clone)]
pub struct HostIpInventory {
    pub lan_ipv4s: Vec<String>,
    pub stable_ipv6s: Vec<String>,
    pub tun_proxy_detected: bool,
}

/// Collects real physical LAN IPv4 addresses and stable global IPv6 addresses,
/// strictly filtering out Clash/proxy TUN (198.18.0.0/15), VMware, Hyper-V, and loopback adapters.
pub fn collect_host_ip_inventory() -> HostIpInventory {
    let mut ipv4_candidates: Vec<(u8, String)> = Vec::new();
    let mut ipv6s: Vec<String> = Vec::new();
    let mut tun_proxy_detected = false;

    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            let lower = iface.name.to_lowercase();
            let is_virtual = lower.contains("vmware")
                || lower.contains("vmnet")
                || lower.contains("virtual")
                || lower.contains("vethernet")
                || lower.contains("wintun")
                || lower.contains("tun")
                || lower.contains("tap")
                || lower.contains("xxyun")
                || lower.contains("clash")
                || lower.contains("mihomo")
                || lower.contains("sing-box")
                || lower.contains("hyper-v")
                || lower.contains("wsl");

            match iface.ip() {
                IpAddr::V4(ip) => {
                    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
                        continue;
                    }
                    let oct = ip.octets();
                    if oct[0] == 198 && (oct[1] == 18 || oct[1] == 19) {
                        tun_proxy_detected = true;
                        continue;
                    }
                    let prio = if is_virtual {
                        3
                    } else if oct[0] == 192 && oct[1] == 168 {
                        0
                    } else if oct[0] == 10 || (oct[0] == 172 && (16..=31).contains(&oct[1])) {
                        1
                    } else {
                        2
                    };
                    let s = ip.to_string();
                    if !ipv4_candidates.iter().any(|(_, existing)| existing == &s) {
                        ipv4_candidates.push((prio, s));
                    }
                }
                IpAddr::V6(ip) => {
                    if !is_virtual && is_global_ipv6(ip) {
                        let s = ip.to_string();
                        if !ipv6s.contains(&s) {
                            ipv6s.push(s);
                        }
                    }
                }
            }
        }
    }

    ipv4_candidates.sort_by_key(|(prio, _)| *prio);
    let mut lan_ipv4s: Vec<String> = ipv4_candidates
        .into_iter()
        .filter(|(prio, _)| *prio < 3)
        .map(|(_, s)| s)
        .collect();

    if lan_ipv4s.is_empty() {
        lan_ipv4s.push(Ipv4Addr::LOCALHOST.to_string());
    }

    HostIpInventory {
        lan_ipv4s,
        stable_ipv6s: ipv6s,
        tun_proxy_detected,
    }
}

pub fn collect_host_ips() -> (Vec<String>, Vec<String>) {
    let inv = collect_host_ip_inventory();
    (inv.lan_ipv4s, inv.stable_ipv6s)
}

fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg0 = ip.segments()[0];
    (seg0 & 0xffc0) != 0xfe80 && (seg0 & 0xfe00) != 0xfc00
}

pub fn detect_virtual_audio_sink() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_SoundDevice | Select-Object -ExpandProperty Name",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("Steam Streaming Speakers")
            || trimmed.contains("VB-Audio Virtual Cable")
            || trimmed.contains("CABLE Input")
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn evaluate_network_health(
    inv: &HostIpInventory,
    bonjour_active: bool,
    virtual_audio_sink: Option<String>,
    stun_public_addr: Option<String>,
    nat_type: String,
) -> NetworkHealth {
    let has_global_ipv6 = !inv.stable_ipv6s.is_empty();
    let mut diag = if has_global_ipv6 {
        "已检测到稳定公网 IPv6，支持单 UDP 双向打洞满速直连。".to_string()
    } else {
        "当前物理网卡暂未分到公网 IPv6（局域网可正常高速直连；外网建议开启光猫/路由器 IPv6 或通过免费加密信令 STUN 打洞）。".to_string()
    };
    if inv.tun_proxy_detected {
        diag.push_str(" 检测到代理 TUN 虚拟网卡 (198.18.x.x)，已自动过滤避开；外网打洞建议将 LumaDesk 加入代理直连规则。");
    }
    NetworkHealth {
        has_global_ipv6,
        bonjour_active,
        tun_proxy_detected: inv.tun_proxy_detected,
        virtual_audio_sink,
        ipv6_diagnostic: diag,
        stun_public_addr,
        nat_type,
    }
}

/// V5 Unified Single-UDP Bonjour mDNS advertiser (`_lumadesk._udp.local.`) bound ONLY to the
/// real physical LAN IPv4 address. Works 100% under Free Apple ID sideloading.
pub fn start_bonjour_advertiser(store: &HostStateStore, gpu_name: &str) -> Option<ServiceDaemon> {
    let mdns = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            warn!("Bonjour mDNS daemon init failed: {e}");
            return None;
        }
    };

    let st = store.state();
    let inv = collect_host_ip_inventory();
    let primary_ip = inv
        .lan_ipv4s
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".into());
    let res_text = enumerate_displays()
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|d| format!("{}x{}@{}Hz", d.info.width, d.info.height, d.info.refresh_hz))
        .unwrap_or_else(|| "1920x1080@60Hz".into());

    let mut props = HashMap::new();
    props.insert("host_id".to_string(), st.host_id.clone());
    props.insert("device_code".to_string(), st.device_code.clone());
    props.insert("host_name".to_string(), st.host_name.clone());
    props.insert("gpu".to_string(), gpu_name.to_string());
    props.insert("res".to_string(), res_text);
    props.insert("media_port".to_string(), st.settings.media_port.to_string());
    props.insert("id_fp".to_string(), store.identity().fingerprint());
    props.insert("proto".to_string(), PROTOCOL_VERSION.to_string());

    let service_type = "_lumadesk._udp.local.";
    let instance_name = format!("LumaDesk-{}", &st.device_code);
    let host_fqdn = format!(
        "{}.local.",
        st.host_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .trim_matches('-')
            .to_lowercase()
    );
    let safe_fqdn = if host_fqdn == ".local." {
        "lumadesk-pc.local.".to_string()
    } else {
        host_fqdn
    };

    match ServiceInfo::new(
        service_type,
        &instance_name,
        &safe_fqdn,
        &primary_ip,
        st.settings.media_port,
        Some(props),
    ) {
        Ok(info) => {
            if let Err(e) = mdns.register(info) {
                warn!("Bonjour mDNS register failed: {e}");
                return None;
            }
            info!(
                "Bonjour mDNS active: {} ({}) -> {}:{}",
                service_type, instance_name, primary_ip, st.settings.media_port
            );
            Some(mdns)
        }
        Err(e) => {
            warn!("Bonjour ServiceInfo build failed: {e}");
            None
        }
    }
}

pub fn spawn_lan_discovery(store: HostStateStore, gpu_name: String) {
    tokio::spawn(async move {
        let bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_DISCOVERY_PORT));
        let sock = match socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        ) {
            Ok(s) => s,
            Err(e) => {
                warn!("LAN discovery socket create failed: {e}");
                return;
            }
        };
        let _ = sock.set_reuse_address(true);
        let _ = sock.set_broadcast(true);
        let _ = sock.set_nonblocking(true);
        if let Err(e) = sock.bind(&bind_addr.into()) {
            warn!("LAN discovery bind on {} failed: {e}", bind_addr);
            return;
        }
        let std_sock: UdpSocket = sock.into();
        let udp = match TokioUdpSocket::from_std(std_sock) {
            Ok(u) => u,
            Err(e) => {
                warn!("Tokio LAN discovery socket failed: {e}");
                return;
            }
        };

        let mut buf = [0u8; 512];
        let mut beacon_interval = tokio::time::interval(Duration::from_secs(3));
        let bcast_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), DEFAULT_DISCOVERY_PORT);

        loop {
            tokio::select! {
                _ = beacon_interval.tick() => {
                    let pkt = build_announcement_packet(&store, &gpu_name);
                    let _ = udp.send_to(&pkt, bcast_target).await;
                }
                res = udp.recv_from(&mut buf) => {
                    if let Ok((len, peer)) = res {
                        if len >= 5 && &buf[..4] == &DISCOVERY_MAGIC && buf[4] == b'?' {
                            debug!("Received LAN discovery probe from {peer}");
                            let pkt = build_announcement_packet(&store, &gpu_name);
                            let _ = udp.send_to(&pkt, peer).await;
                        }
                    }
                }
            }
        }
    });
}

fn build_announcement_packet(store: &HostStateStore, gpu_name: &str) -> Vec<u8> {
    let st = store.state();
    let res_text = enumerate_displays()
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|d| format!("{}x{} @{}Hz", d.info.width, d.info.height, d.info.refresh_hz))
        .unwrap_or_else(|| "1920x1080".into());
    let ann = DiscoveryAnnouncement {
        host_id: st.host_id,
        device_code: st.device_code,
        host_name: st.host_name,
        media_port: st.settings.media_port,
        gpu_name: gpu_name.to_string(),
        resolution: res_text,
        identity_fp: store.identity().fingerprint(),
        protocol_version: PROTOCOL_VERSION,
    };
    let json = serde_json::to_vec(&ann).unwrap_or_default();
    let mut pkt = Vec::with_capacity(5 + json.len());
    pkt.extend_from_slice(&DISCOVERY_MAGIC);
    pkt.push(b'!');
    pkt.extend_from_slice(&json);
    pkt
}
