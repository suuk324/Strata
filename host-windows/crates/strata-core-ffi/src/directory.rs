use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, SocketAddrV4};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::CardRecord;

/// Matches encrypted `DeviceCard` JSON published by `lumadesk-host`.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct GroupCardPayload {
    #[serde(default, alias = "host_name")]
    pub name: String,
    #[serde(default)]
    pub os: String,
    #[serde(default, alias = "gpu_name")]
    pub gpu: String,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    #[serde(default)]
    pub identity_pub_b64: Option<String>,
    #[serde(default, alias = "mac_addr")]
    pub mac: Option<String>,
    #[serde(default)]
    pub allow_direct: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct LanPeerInput {
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_code: Option<String>,
    #[serde(default, alias = "name")]
    pub host_name: String,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default, alias = "gpu")]
    pub gpu_name: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default, alias = "mac")]
    pub mac_addr: Option<String>,
    #[serde(default)]
    pub lan_ips: Vec<String>,
    #[serde(default)]
    pub ipv6_addrs: Vec<String>,
    #[serde(default)]
    pub mesh_ips: Vec<String>,
    #[serde(default)]
    pub media_port: u16,
    #[serde(default)]
    pub ed25519_hex: Option<String>,
    #[serde(default)]
    pub id_fp: Option<String>,
    #[serde(default)]
    pub is_usb: bool,
    #[serde(default)]
    pub allow_direct: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MergedDeviceView {
    pub device_id: String,
    pub device_code: String,
    pub host_name: String,
    pub os: String,
    pub gpu_name: String,
    pub resolution: String,
    pub mac_addr: Option<String>,
    pub identity_pub_b64: Option<String>,
    pub ed25519_hex: Option<String>,
    pub online: bool,
    pub allow_direct: bool,
    pub lan_reachable: bool,
    pub usb_reachable: bool,
    pub wol_capable: bool,
    pub source: &'static str,
    pub lan_ips: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub mesh_ips: Vec<String>,
    pub media_port: u16,
    pub updated_at: u64,
}

#[derive(Clone)]
struct GroupPeerState {
    device_id: String,
    online: bool,
    updated_at: u64,
    card: GroupCardPayload,
}

#[derive(Debug, Clone)]
pub struct ResolvedOfflineEndpoints {
    pub device_id: String,
    pub device_code: String,
    pub pinned_peer: Option<[u8; 32]>,
    pub addrs: Vec<SocketAddr>,
    pub is_usb: bool,
}

#[derive(Default)]
pub struct DeviceDirectory {
    local_device_id: String,
    secret: Option<GroupSecret>,
    group_peers: HashMap<String, GroupPeerState>,
    lan_peers: HashMap<String, LanPeerInput>,
    removed_group_ids: std::collections::HashSet<String>,
}

impl DeviceDirectory {
    pub fn new(local_device_id: String, secret: Option<GroupSecret>) -> Self {
        Self {
            local_device_id,
            secret,
            ..Self::default()
        }
    }

    pub fn replace_group_cards(&mut self, records: Vec<CardRecord>) {
        self.group_peers.clear();
        self.removed_group_ids.clear();
        for rec in records {
            self.upsert_group_card(rec);
        }
    }

    pub fn upsert_group_card(&mut self, rec: CardRecord) {
        if rec.device_id == self.local_device_id {
            return;
        }
        let Some(secret) = &self.secret else {
            return;
        };
        let Ok(card) = secret.open::<GroupCardPayload>(
            &EnvelopeContext::Card {
                device: &rec.device_id,
            },
            &rec.ciphertext,
        ) else {
            return;
        };
        self.removed_group_ids.remove(&rec.device_id);
        self.group_peers.insert(
            rec.device_id.clone(),
            GroupPeerState {
                device_id: rec.device_id,
                online: rec.online,
                updated_at: rec.updated_at,
                card,
            },
        );
    }

    pub fn remove_group_card(&mut self, device_id: &str) {
        self.group_peers.remove(device_id);
        self.removed_group_ids.insert(device_id.to_string());
    }

    pub fn set_group_presence(&mut self, device_id: &str, online: bool) -> bool {
        if let Some(peer) = self.group_peers.get_mut(device_id) {
            peer.online = online;
            return true;
        }
        false
    }

    pub fn mark_all_group_offline(&mut self) -> bool {
        let mut changed = false;
        for peer in self.group_peers.values_mut() {
            if peer.online {
                peer.online = false;
                changed = true;
            }
        }
        changed
    }

    pub fn inject_lan_peer(&mut self, mut peer: LanPeerInput) -> bool {
        if peer.device_id.trim().is_empty() && peer.lan_ips.is_empty() && peer.ipv6_addrs.is_empty() {
            return false;
        }
        if peer.device_id == self.local_device_id {
            return false;
        }
        if peer.media_port == 0 {
            peer.media_port = strata_core::v5::lan::LAN_PORT;
        }
        if peer.device_id.trim().is_empty() {
            let basis = peer
                .ed25519_hex
                .as_deref()
                .or_else(|| peer.lan_ips.first().map(String::as_str))
                .unwrap_or("lan-peer");
            let digest = Sha256::digest(basis.as_bytes());
            peer.device_id = format!("lan-{}", hex::encode(&digest[..8]));
        }
        self.lan_peers.insert(peer.device_id.clone(), peer);
        true
    }

    pub fn remove_lan_peer(&mut self, device_id: &str) -> bool {
        self.lan_peers.remove(device_id).is_some()
    }

    pub fn snapshot(&self) -> Vec<MergedDeviceView> {
        let mut matched_lan_keys = std::collections::HashSet::new();
        let mut list = Vec::with_capacity(self.group_peers.len() + self.lan_peers.len());

        for g in self.group_peers.values() {
            let group_pub = g.card.identity_pub_b64.as_deref().and_then(decode_pubkey_b64);
            let group_hex = group_pub.map(hex::encode);
            let matched_lan = self.find_matching_lan(&g.device_id, group_hex.as_deref(), g.card.device_code.as_deref());
            if let Some((lan_key, _)) = matched_lan {
                matched_lan_keys.insert(lan_key.to_string());
            }
            let lan = matched_lan.map(|(_, v)| v);
            let lan_ips = lan.map(|l| l.lan_ips.clone()).unwrap_or_default();
            let ipv6_addrs = lan.map(|l| l.ipv6_addrs.clone()).unwrap_or_default();
            let mesh_ips = lan.map(|l| l.mesh_ips.clone()).unwrap_or_default();
            let usb_reachable = lan.is_some_and(lan_is_usb);
            let lan_reachable = !lan_ips.is_empty() || !ipv6_addrs.is_empty() || !mesh_ips.is_empty();
            let os = if !g.card.os.is_empty() {
                g.card.os.clone()
            } else {
                lan.and_then(|l| l.os.clone()).unwrap_or_else(|| "Windows".to_string())
            };
            let mac_addr = non_empty_opt(g.card.mac.clone())
                .or_else(|| lan.and_then(|l| non_empty_opt(l.mac_addr.clone())));
            let allow_direct = g.card.allow_direct || lan.and_then(|l| l.allow_direct).unwrap_or(false);
            let wol_capable = !g.online
                && allow_direct
                && !usb_reachable
                && is_wol_capable(&os, mac_addr.as_deref(), lan_reachable, !lan_ips.is_empty());
            let ed25519_hex = group_hex.or_else(|| lan.and_then(|l| normalize_hex_pubkey(l.ed25519_hex.as_deref())));
            let identity_pub_b64 = g.card.identity_pub_b64.clone().or_else(|| {
                ed25519_hex
                    .as_deref()
                    .and_then(decode_pubkey_hex)
                    .map(|k| base64::engine::general_purpose::STANDARD.encode(k))
            });

            list.push(MergedDeviceView {
                device_id: g.device_id.clone(),
                device_code: g
                    .card
                    .device_code
                    .clone()
                    .or_else(|| lan.and_then(|l| l.device_code.clone()))
                    .unwrap_or_default(),
                host_name: non_empty_or(&g.card.name, lan.map(|l| l.host_name.as_str()).unwrap_or(&g.device_id)),
                os,
                gpu_name: non_empty_or(&g.card.gpu, lan.and_then(|l| l.gpu_name.as_deref()).unwrap_or("")),
                resolution: non_empty_or(
                    &g.card.resolution,
                    lan.and_then(|l| l.resolution.as_deref()).unwrap_or(""),
                ),
                mac_addr,
                identity_pub_b64,
                ed25519_hex,
                online: g.online || lan_reachable || usb_reachable,
                allow_direct,
                lan_reachable,
                usb_reachable,
                wol_capable,
                source: if lan.is_some() { "both" } else { "group" },
                lan_ips,
                ipv6_addrs,
                mesh_ips,
                media_port: lan.map(|l| l.media_port).unwrap_or(strata_core::v5::lan::LAN_PORT),
                updated_at: g.updated_at,
            });
        }

        for (lan_key, l) in &self.lan_peers {
            if matched_lan_keys.contains(lan_key) {
                continue;
            }
            let ed_hex = normalize_hex_pubkey(l.ed25519_hex.as_deref());
            let identity_pub_b64 = ed_hex
                .as_deref()
                .and_then(decode_pubkey_hex)
                .map(|k| base64::engine::general_purpose::STANDARD.encode(k));
            let os = l.os.clone().unwrap_or_else(|| "Windows".to_string());
            let usb_reachable = lan_is_usb(l);
            let lan_reachable = !l.lan_ips.is_empty() || !l.ipv6_addrs.is_empty() || !l.mesh_ips.is_empty();
            let mac_addr = non_empty_opt(l.mac_addr.clone());
            let allow_direct = l.allow_direct.unwrap_or(true);
            let wol_capable = allow_direct
                && !usb_reachable
                && is_wol_capable(&os, mac_addr.as_deref(), lan_reachable, !l.lan_ips.is_empty());

            list.push(MergedDeviceView {
                device_id: l.device_id.clone(),
                device_code: l.device_code.clone().unwrap_or_default(),
                host_name: non_empty_or(&l.host_name, &l.device_id),
                os,
                gpu_name: l.gpu_name.clone().unwrap_or_default(),
                resolution: l.resolution.clone().unwrap_or_default(),
                mac_addr,
                identity_pub_b64,
                ed25519_hex: ed_hex,
                online: lan_reachable || usb_reachable,
                allow_direct,
                lan_reachable,
                usb_reachable,
                wol_capable,
                source: "lan",
                lan_ips: l.lan_ips.clone(),
                ipv6_addrs: l.ipv6_addrs.clone(),
                mesh_ips: l.mesh_ips.clone(),
                media_port: if l.media_port == 0 {
                    strata_core::v5::lan::LAN_PORT
                } else {
                    l.media_port
                },
                updated_at: 0,
            });
        }

        list.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| b.lan_reachable.cmp(&a.lan_reachable))
                .then_with(|| a.host_name.cmp(&b.host_name))
        });
        list
    }

    pub fn resolve_peer(&self, peer_id: &str) -> (Option<[u8; 32]>, Option<ResolvedOfflineEndpoints>) {
        let snap = self.snapshot();
        let entry = snap.iter().find(|d| {
            d.device_id == peer_id
                || (!d.device_code.is_empty() && d.device_code == peer_id)
                || d.ed25519_hex.as_deref() == Some(peer_id)
        });
        let Some(dev) = entry else {
            return (None, None);
        };
        let pinned_peer = dev
            .identity_pub_b64
            .as_deref()
            .and_then(decode_pubkey_b64)
            .or_else(|| dev.ed25519_hex.as_deref().and_then(decode_pubkey_hex));

        let mut addrs = Vec::new();
        let port = if dev.media_port == 0 {
            strata_core::v5::lan::LAN_PORT
        } else {
            dev.media_port
        };
        for ip_s in dev
            .lan_ips
            .iter()
            .chain(dev.ipv6_addrs.iter())
            .chain(dev.mesh_ips.iter())
        {
            if let Ok(ip) = ip_s.parse::<IpAddr>() {
                let sa = SocketAddr::new(ip, port);
                if !addrs.contains(&sa) {
                    addrs.push(sa);
                }
            }
        }
        let offline = if addrs.is_empty() {
            None
        } else {
            Some(ResolvedOfflineEndpoints {
                device_id: dev.device_id.clone(),
                device_code: dev.device_code.clone(),
                pinned_peer,
                addrs,
                is_usb: dev.usb_reachable,
            })
        };
        (pinned_peer, offline)
    }

    fn find_matching_lan(
        &self,
        group_device_id: &str,
        group_ed25519_hex: Option<&str>,
        group_device_code: Option<&str>,
    ) -> Option<(&str, &LanPeerInput)> {
        if let Some((k, v)) = self.lan_peers.get_key_value(group_device_id) {
            return Some((k.as_str(), v));
        }
        if let Some(hex) = group_ed25519_hex {
            if let Some((k, v)) = self.lan_peers.iter().find(|(_, p)| {
                normalize_hex_pubkey(p.ed25519_hex.as_deref()).as_deref() == Some(hex)
            }) {
                return Some((k.as_str(), v));
            }
        }
        if let Some(code) = group_device_code.filter(|c| !c.is_empty()) {
            let matches: Vec<_> = self
                .lan_peers
                .iter()
                .filter(|(_, p)| p.device_code.as_deref() == Some(code))
                .collect();
            if matches.len() == 1 {
                return Some((matches[0].0.as_str(), matches[0].1));
            }
        }
        None
    }
}

pub fn build_client_card_ciphertext(
    secret: &GroupSecret,
    device_id: &str,
    name: &str,
    os: &str,
    identity: &lumadesk_proto::crypto::HostIdentity,
) -> anyhow::Result<String> {
    let card = GroupCardPayload {
        name: name.to_string(),
        os: os.to_string(),
        gpu: String::new(),
        resolution: String::new(),
        fingerprint: identity.fingerprint(),
        device_code: None,
        identity_pub_b64: Some(base64::engine::general_purpose::STANDARD.encode(identity.public_bytes())),
        mac: None,
        allow_direct: false,
    };
    secret.seal(&EnvelopeContext::Card { device: device_id }, &card)
}

pub fn decode_pubkey_b64(raw: &str) -> Option<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .ok()?;
    bytes.try_into().ok()
}

pub fn decode_pubkey_hex(raw: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(raw.trim()).ok()?;
    bytes.try_into().ok()
}

fn normalize_hex_pubkey(raw: Option<&str>) -> Option<String> {
    raw.and_then(decode_pubkey_hex).map(hex::encode)
}

/// Derives host's assistance PIN salt matching `lumadesk-host/src/device_group/v5.rs`.
pub fn derive_host_assistance_salt(host_ed25519_pub: &[u8; 32], device_code: &str) -> [u8; 16] {
    let mut ctx = Vec::with_capacity(24 + device_code.len());
    ctx.extend_from_slice(b"strata-v5-assistance-");
    ctx.extend_from_slice(device_code.as_bytes());
    let mac = lumadesk_proto::crypto::hmac_sha256(host_ed25519_pub, &ctx);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&mac[..16]);
    salt
}

fn lan_is_usb(peer: &LanPeerInput) -> bool {
    if peer.is_usb {
        return true;
    }
    peer.lan_ips.iter().any(|raw| {
        raw.parse::<SocketAddrV4>()
            .map(|sa| *sa.ip())
            .or_else(|_| raw.parse::<std::net::Ipv4Addr>())
            .is_ok_and(|ip| {
                let o = ip.octets();
                (o[0] == 169 && o[1] == 254)
                    || (o[0] == 172 && o[1] == 20 && o[2] == 10)
                    || (o[0] == 192 && o[1] == 168 && o[2] == 42)
            })
    })
}

fn is_wol_capable(os: &str, mac: Option<&str>, lan_reachable: bool, has_lan_ip: bool) -> bool {
    let valid_mac = mac.is_some_and(|m| m.split([':', '-']).filter(|s| s.len() == 2).count() == 6);
    os.eq_ignore_ascii_case("Windows") && valid_mac && (lan_reachable || has_lan_ip)
}

fn non_empty_opt(s: Option<String>) -> Option<String> {
    s.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn non_empty_or(primary: &str, fallback: &str) -> String {
    if !primary.trim().is_empty() {
        primary.to_string()
    } else {
        fallback.to_string()
    }
}
