//! Offline LAN & USB mDNS peer discovery (`_strata-remote._udp.local.` + legacy `_lumadesk._udp.local.`).

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::Serialize;
use strata_core::v5::lan::{
    DiscoveryIdentity, DiscoveryRecord, LEGACY_MDNS_SERVICE, MDNS_SERVICE,
};

#[derive(Debug, Clone, Serialize)]
pub struct LanPeerCard {
    pub host_id: String,
    pub name: String,
    pub os: String,
    pub device_code: String,
    pub pubkey_b64: String,
    pub fingerprint: String,
    pub endpoint: String,
    pub port: u16,
    pub usb_direct: bool,
    pub v5_capable: bool,
    #[serde(skip)]
    pub addr: SocketAddr,
    #[serde(skip)]
    pub seen_at: Instant,
}

pub struct LanDiscoveryWatcher {
    peers: Arc<Mutex<HashMap<String, LanPeerCard>>>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for LanDiscoveryWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

impl LanDiscoveryWatcher {
    pub fn start(local_host_id: String, local_device_code: String) -> Self {
        let peers = Arc::new(Mutex::new(HashMap::<String, LanPeerCard>::new()));
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let peers_bg = peers.clone();

        std::thread::Builder::new()
            .name("strata-mdns-browse".into())
            .spawn(move || {
                let Ok(mdns) = ServiceDaemon::new() else {
                    tracing::warn!("Failed to start mDNS browser daemon");
                    return;
                };
                let rx_v5 = mdns.browse(MDNS_SERVICE).ok();
                let rx_legacy = mdns.browse(LEGACY_MDNS_SERVICE).ok();

                loop {
                    if *stop_rx.borrow() {
                        break;
                    }
                    if let Some(rx) = &rx_v5 {
                        while let Ok(ev) = rx.try_recv() {
                            handle_mdns_event(
                                MDNS_SERVICE,
                                ev,
                                &local_host_id,
                                &local_device_code,
                                &peers_bg,
                            );
                        }
                    }
                    if let Some(rx) = &rx_legacy {
                        while let Ok(ev) = rx.try_recv() {
                            handle_mdns_event(
                                LEGACY_MDNS_SERVICE,
                                ev,
                                &local_host_id,
                                &local_device_code,
                                &peers_bg,
                            );
                        }
                    }

                    // Prune stale LAN entries (> 45s without re-announce)
                    {
                        let mut guard = peers_bg.lock().unwrap();
                        guard.retain(|_, p| p.seen_at.elapsed() < Duration::from_secs(45));
                    }

                    if stop_rx.has_changed().unwrap_or(true) && *stop_rx.borrow_and_update() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }

                let _ = mdns.shutdown();
            })
            .ok();

        Self {
            peers,
            stop: stop_tx,
        }
    }

    pub fn snapshot(&self) -> Vec<LanPeerCard> {
        let mut list: Vec<LanPeerCard> = self
            .peers
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.seen_at.elapsed() < Duration::from_secs(45))
            .cloned()
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}

fn handle_mdns_event(
    service: &str,
    ev: ServiceEvent,
    local_host_id: &str,
    local_device_code: &str,
    peers: &Arc<Mutex<HashMap<String, LanPeerCard>>>,
) {
    match ev {
        ServiceEvent::ServiceResolved(info) => {
            let mut props = BTreeMap::new();
            for prop in info.get_properties().iter() {
                props.insert(prop.key().to_string(), prop.val_str().to_string());
            }
            let addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
            if addrs.is_empty() {
                return;
            }
            let port = info.get_port();
            let fullname = info.get_fullname().to_string();

            let Ok(rec) = DiscoveryRecord::from_resolved(service, fullname.clone(), port, addrs, &props) else {
                return;
            };
            let Some(best_addr) = pick_best_addr(&rec.addresses) else {
                return;
            };
            let usb_direct = is_likely_usb_ip(&best_addr.ip());
            let device_code = props
                .get("code")
                .or_else(|| props.get("device_code"))
                .cloned()
                .unwrap_or_default();
            let display_name = props
                .get("name")
                .or_else(|| props.get("host_name"))
                .cloned()
                .unwrap_or_else(|| {
                    rec.instance
                        .split('.')
                        .next()
                        .unwrap_or(&rec.instance)
                        .to_string()
                });

            let (host_id, pubkey_b64, fingerprint, v5_capable) = match &rec.metadata {
                DiscoveryIdentity::V5(v5) => (
                    v5.device_id.clone(),
                    base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        v5.identity_key,
                    ),
                    hex::encode(&v5.identity_key[..8]),
                    true,
                ),
                DiscoveryIdentity::Legacy {
                    host_id,
                    fingerprint,
                } => (
                    host_id.clone(),
                    String::new(),
                    fingerprint.clone().unwrap_or_default(),
                    false,
                ),
            };

            if host_id == local_host_id
                || (!local_device_code.is_empty() && device_code == local_device_code)
            {
                return;
            }
            let card = LanPeerCard {
                host_id: host_id.clone(),
                name: display_name,
                os: "Windows".into(),
                device_code,
                pubkey_b64,
                fingerprint,
                endpoint: best_addr.to_string(),
                port: best_addr.port(),
                usb_direct,
                v5_capable,
                addr: best_addr,
                seen_at: Instant::now(),
            };
            peers.lock().unwrap().insert(host_id, card);
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            let short = fullname.split('.').next().unwrap_or(&fullname);
            peers
                .lock()
                .unwrap()
                .retain(|id, _| !short.contains(id) && !id.contains(short));
        }
        _ => {}
    }
}

fn pick_best_addr(addrs: &[SocketAddr]) -> Option<SocketAddr> {
    if let Some(usb) = addrs.iter().find(|a| is_likely_usb_ip(&a.ip())) {
        return Some(*usb);
    }
    if let Some(v4) = addrs.iter().find(|a| a.ip().is_ipv4()) {
        return Some(*v4);
    }
    addrs.first().copied()
}

fn is_likely_usb_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            // USB RNDIS / APIPA / Android USB tethering subnets
            (o[0] == 169 && o[1] == 254)
                || (o[0] == 192 && o[1] == 168 && (o[2] == 42 || o[2] == 137))
        }
        IpAddr::V6(_) => false,
    }
}
