use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lumadesk_capture::enumerate_displays;
use lumadesk_proto::control::DiscoveryAnnouncement;
use lumadesk_proto::{DEFAULT_DISCOVERY_PORT, DISCOVERY_MAGIC, PROTOCOL_VERSION};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use tokio::net::UdpSocket as TokioUdpSocket;
use tracing::{debug, info, warn};

use crate::state::{HostStateStore, NetworkHealth};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostIpInventory {
    pub lan_ipv4s: Vec<String>,
    pub stable_ipv6s: Vec<String>,
    pub mesh_ipv4s: Vec<String>,
    pub ipv6_bypass_if: Option<u32>,
    pub tun_proxy_detected: bool,
    pub primary_mac: Option<String>,
}

static CACHED_PRIMARY_MAC: OnceLock<Option<String>> = OnceLock::new();

/// Queries the active physical network adapter's MAC address once (zero-window) for WOL wake-on-LAN.
pub fn detect_primary_mac_address() -> Option<String> {
    CACHED_PRIMARY_MAC
        .get_or_init(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let out = std::process::Command::new("powershell")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "-NoProfile",
                    "-Command",
                    "Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.HardwareInterface -eq $true } | Select-Object -First 1 -ExpandProperty MacAddress",
                ])
                .output()
                .ok()?;
            let mac = String::from_utf8_lossy(&out.stdout).trim().replace('-', ":");
            if mac.len() == 17 {
                Some(mac.to_uppercase())
            } else {
                None
            }
        })
        .clone()
}

/// Collects real physical LAN IPv4 addresses, stable global IPv6 addresses, and Tailscale/EasyTier
/// virtual mesh IPs (100.64.0.0/10), while strictly filtering out Clash/proxy TUN (198.18.0.0/15),
/// VMware, Hyper-V, and loopback adapters.
pub fn collect_host_ip_inventory() -> HostIpInventory {
    let mut ipv4_candidates: Vec<(u8, String)> = Vec::new();
    let mut ipv6_bypass_if = None;
    let mut ipv6s: Vec<String> = Vec::new();
    let mut mesh_ipv4s: Vec<String> = Vec::new();
    let mut tun_proxy_detected = false;

    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            let lower = iface.name.to_lowercase();
            let is_mesh_iface = lower.contains("tailscale")
                || lower.contains("easytier")
                || lower.contains("zerotier")
                || lower.contains("wireguard");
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
                || lower.contains("vbox")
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
                    // Tailscale / EasyTier CGNAT mesh range 100.64.0.0/10
                    let is_cgnat_mesh = oct[0] == 100 && (64..=127).contains(&oct[1]);
                    if is_mesh_iface || is_cgnat_mesh {
                        let s = ip.to_string();
                        if !mesh_ipv4s.contains(&s) {
                            mesh_ipv4s.push(s);
                        }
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
                    if !is_virtual && !is_mesh_iface && is_global_ipv6(ip) {
                        ipv6_bypass_if = ipv6_bypass_if.or_else(|| iface.index.filter(|index| is_up_physical_interface(*index)));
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
        ipv6_bypass_if,
        mesh_ipv4s,
        tun_proxy_detected,
        primary_mac: detect_primary_mac_address(),
    }
}

pub fn collect_host_ips() -> (Vec<String>, Vec<String>) {
    let inv = collect_host_ip_inventory();
    (inv.lan_ipv4s, inv.stable_ipv6s)
}

fn is_up_physical_interface(index: u32) -> bool {
    use windows::Win32::NetworkManagement::{
        IpHelper::{GetIfEntry2, MIB_IF_ROW2},
        Ndis::IfOperStatusUp,
    };

    let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
    // HardwareInterface is the first bit of MIB_IF_ROW2.InterfaceAndOperStatusFlags.
    index != 0 && unsafe { GetIfEntry2(&mut row) }.is_ok()
        && row.OperStatus == IfOperStatusUp
        && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0
}

pub(crate) fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xe000 == 0x2000
}

pub fn detect_virtual_audio_sink() -> Option<String> {
    lumadesk_audio::mute::enumerate_active_render_endpoints()
        .ok()?
        .into_iter()
        .find(|endpoint| endpoint.is_virtual_sink)
        .map(|endpoint| endpoint.friendly_name)
}

pub fn evaluate_network_health(
    inv: &HostIpInventory,
    bonjour_active: bool,
    virtual_audio_sink: Option<String>,
    stun_public_addr: Option<String>,
    nat_type: String,
    signaling_online: bool,
) -> NetworkHealth {
    let has_global_ipv6 = !inv.stable_ipv6s.is_empty();
    let has_mesh = !inv.mesh_ipv4s.is_empty();
    let mut diag = if has_global_ipv6 {
        "已检测到公网 IPv6。请从计划使用的外部网络试连确认。".to_string()
    } else if has_mesh {
        "已检测到虚拟组网地址。组网对端是否可达仍需试连。".to_string()
    } else if inv.tun_proxy_detected {
        "检测到本机开启了代理 TUN 虚拟网卡 (198.18.x.x)，且暂无公网 IPv6：外网打洞流量易被代理接管，建议启用自定义 TURN 中继或将 Strata 加入代理直连规则。".to_string()
    } else if signaling_online && stun_public_addr.is_some() {
        if nat_type.contains("Symmetric") {
            "加密信令在线，检测到对称型 NAT，可能限制直连。外网连接尚未验证。".to_string()
        } else {
            "加密信令在线，已获得 STUN 映射地址。外网连接尚未验证。".to_string()
        }
    } else {
        "当前未检测到公网 IPv6 或可用的外网候选路径。可以先在同一局域网内试连。".to_string()
    };
    if inv.tun_proxy_detected && (has_global_ipv6 || has_mesh) {
        diag.push_str(" 已自动过滤代理 TUN 虚拟网卡 (198.18.x.x)。");
    }
    NetworkHealth {
        has_global_ipv6,
        // Address and relay discovery never provide endpoint-to-endpoint verification.
        wan_verification: Default::default(),
        bonjour_active,
        tun_proxy_detected: inv.tun_proxy_detected,
        virtual_audio_sink,
        ipv6_diagnostic: diag,
        stun_public_addr,
        nat_type,
        signaling_online,
        mesh_ips: inv.mesh_ipv4s.clone(),
        primary_mac: inv.primary_mac.clone(),
        turn_relay_active: false,
        turn_transport: None,
        turn_relay_addr: None,
        supports_hdr10: false,
        supports_yuv444: false,
        firewall_rule_ok: true,
        ipv6_binding_disabled: false,
        upnp_public_addr: None,
        tun_bypass_active: false,
    }
}

#[cfg(test)]
mod network_health_tests {
    use super::*;
    use crate::state::WanVerification;

    #[test]
    fn ipv6_tun_bypass_applies_only_to_global_unicast() {
        for address in ["2000::1", "2409::1", "3fff::1"] {
            assert!(is_global_ipv6(address.parse().unwrap()));
        }
        for address in ["::", "::1", "::ffff:192.0.2.1", "fe80::1", "fd00::1", "ff02::1", "4000::1"] {
            assert!(!is_global_ipv6(address.parse().unwrap()));
        }
    }

    #[test]
    fn route_discovery_does_not_verify_external_reachability() {
        let inventory = HostIpInventory {
            ipv6_bypass_if: None,
            lan_ipv4s: Vec::new(),
            stable_ipv6s: vec!["2001:db8::1".into()],
            mesh_ipv4s: vec!["100.64.0.2".into()],
            tun_proxy_detected: false,
            primary_mac: None,
        };
        let health = evaluate_network_health(
            &inventory, true, None, Some("192.0.2.1:47990".into()), "unknown".into(), true,
        );
        assert!(health.has_global_ipv6);
        assert!(health.signaling_online);
        assert_eq!(health.wan_verification, WanVerification::Unverified);
        assert_eq!(serde_json::to_value(health).unwrap()["wan_verification"], "unverified");
    }
}

fn register_bonjour_service(
    mdns: &ServiceDaemon,
    store: &HostStateStore,
    gpu_name: &str,
    inv: &HostIpInventory,
) -> bool {
    let st = store.state();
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
    // Embed real LAN / IPv6 / Mesh IPs & MAC directly in TXT so iOS reads them immediately without fragile reverse-DNS resolution
    props.insert("lan_ips".to_string(), inv.lan_ipv4s.join(","));
    if !inv.stable_ipv6s.is_empty() {
        props.insert("ipv6_addrs".to_string(), inv.stable_ipv6s.iter().take(2).cloned().collect::<Vec<_>>().join(","));
    }
    if !inv.mesh_ipv4s.is_empty() {
        props.insert("mesh_ips".to_string(), inv.mesh_ipv4s.join(","));
    }
    if let Some(ref mac) = inv.primary_mac {
        props.insert("mac".to_string(), mac.clone());
    }

    let service_type = "_lumadesk._udp.local.";
    let instance_name = format!("Strata-{}", &st.device_code);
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
        "strata-pc.local.".to_string()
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
                return false;
            }
            let v5_props = HashMap::from([
                ("v".to_string(), "5".to_string()),
                ("device_id".to_string(), st.host_id.clone()),
                ("ed25519".to_string(), store.identity().public_bytes()
                    .iter().map(|byte| format!("{byte:02x}")).collect::<String>()),
            ]);
            if let Ok(info) = ServiceInfo::new("_strata-remote._udp.local.", &instance_name,
                &safe_fqdn, inv.lan_ipv4s.as_slice(), st.settings.media_port, Some(v5_props))
            {
                if let Err(error) = mdns.register(info) {
                    warn!("v5 Bonjour registration failed: {error}");
                }
            }
            info!(
                "Bonjour mDNS active: {} ({}) -> {}:{} (lan={:?})",
                service_type, instance_name, primary_ip, st.settings.media_port, inv.lan_ipv4s
            );
            true
        }
        Err(e) => {
            warn!("Bonjour ServiceInfo build failed: {e}");
            false
        }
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
    let inv = collect_host_ip_inventory();
    if register_bonjour_service(&mdns, store, gpu_name, &inv) {
        Some(mdns)
    } else {
        None
    }
}

/// Keeps Bonjour mDNS TXT records fresh whenever the user switches Wi-Fi, hotspot, or Ethernet.
pub fn spawn_bonjour_hot_reloader(
    store: HostStateStore,
    gpu_name: String,
    bonjour_active: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let mdns = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => {
                warn!("Bonjour hot-reloader daemon init failed: {e}");
                bonjour_active.store(false, Ordering::Relaxed);
                return;
            }
        };
        let mut last_inv = collect_host_ip_inventory();
        let initial = store.state();
        let mut last_name = initial.host_name;
        let mut last_port = initial.settings.media_port;
        let ok = register_bonjour_service(&mdns, &store, &gpu_name, &last_inv);
        bonjour_active.store(ok, Ordering::Relaxed);

        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let cur = collect_host_ip_inventory();
            let state = store.state();
            if cur.lan_ipv4s != last_inv.lan_ipv4s
                || cur.stable_ipv6s != last_inv.stable_ipv6s
                || cur.mesh_ipv4s != last_inv.mesh_ipv4s
                || state.host_name != last_name
                || state.settings.media_port != last_port
            {
                info!(
                    "Network adapter change detected (LAN {:?} -> {:?}); re-registering Bonjour mDNS",
                    last_inv.lan_ipv4s, cur.lan_ipv4s
                );
                let re_ok = register_bonjour_service(&mdns, &store, &gpu_name, &cur);
                bonjour_active.store(re_ok, Ordering::Relaxed);
                if re_ok {
                    last_inv = cur;
                    last_name = state.host_name;
                    last_port = state.settings.media_port;
                }
            }
        }
    });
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
