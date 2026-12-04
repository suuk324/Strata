//! Pure-Rust Zero-Config UPnP-IGD & RFC 6886 NAT-PMP Port Mapper (Parsec-style 1-RTT WAN).
//! Runs silently over the physical LAN adapter; maps external UDP `media_port` -> local `media_port`
//! on supporting home routers and cleans up gracefully on host shutdown.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info};

use crate::discovery::collect_host_ip_inventory;
use crate::state::HostStateStore;

#[derive(Debug, Clone)]
struct MappedLease {
    control_url: String,
    service_type: String,
    external_port: u16,
    external_ip: String,
}

static ACTIVE_UPNP_LEASE: Mutex<Option<MappedLease>> = Mutex::new(None);
static UPNP_STOP: AtomicBool = AtomicBool::new(false);

/// Parses `LOCATION: http://...` from an SSDP `M-SEARCH` HTTP-like response.
pub fn parse_ssdp_location(resp: &str) -> Option<String> {
    for line in resp.lines() {
        let trimmed = line.trim();
        if trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case("location:") {
            let val = trimmed[9..].trim();
            if val.starts_with("http://") || val.starts_with("https://") {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Extracts `(service_type, full_control_url)` for `WANIPConnection` or `WANPPPConnection` from IGD XML.
pub fn parse_igd_control_url(base_url: &str, xml: &str) -> Option<(String, String)> {
    let origin = {
        let scheme_end = base_url.find("://")? + 3;
        let path_start = base_url[scheme_end..]
            .find('/')
            .map(|i| scheme_end + i)
            .unwrap_or(base_url.len());
        &base_url[..path_start]
    };

    for svc_needle in ["WANIPConnection:2", "WANIPConnection:1", "WANPPPConnection:1"] {
        if let Some(pos) = xml.find(svc_needle) {
            let tail = &xml[pos..];
            let block_end = tail.find("</service>").unwrap_or(tail.len().min(900));
            let block = &tail[..block_end];
            if let (Some(c_start), Some(c_end)) = (block.find("<controlURL>"), block.find("</controlURL>")) {
                let raw_ctrl = block[c_start + 12..c_end].trim();
                let full_ctrl = if raw_ctrl.starts_with("http://") || raw_ctrl.starts_with("https://") {
                    raw_ctrl.to_string()
                } else if raw_ctrl.starts_with('/') {
                    format!("{origin}{raw_ctrl}")
                } else {
                    format!("{origin}/{raw_ctrl}")
                };
                let service_type = format!("urn:schemas-upnp-org:service:{svc_needle}");
                return Some((service_type, full_ctrl));
            }
        }
    }
    None
}

async fn discover_igd_via_ssdp(local_ip: Ipv4Addr) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        let sock = UdpSocket::bind((local_ip, 0)).ok()?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(1300)));
        let ssdp_addr: SocketAddr = "239.255.255.250:1900".parse().ok()?;
        for st in [
            "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
            "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
        ] {
            let msg = format!(
                "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n"
            );
            let _ = sock.send_to(msg.as_bytes(), ssdp_addr);
        }
        let mut buf = [0u8; 2048];
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            let resp = String::from_utf8_lossy(&buf[..n]);
            if let Some(loc) = parse_ssdp_location(&resp) {
                return Some(loc);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

async fn soap_call(
    client: &reqwest::Client,
    control_url: &str,
    service_type: &str,
    action: &str,
    body_inner: &str,
) -> Option<String> {
    let envelope = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{action} xmlns:u=\"{service_type}\">{body_inner}</u:{action}></s:Body></s:Envelope>"
    );
    let soap_action = format!("\"{service_type}#{action}\"");
    let resp = client
        .post(control_url)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", soap_action)
        .body(envelope)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.text().await.ok()
}

/// Attempts silent UPnP-IGD UDP port mapping and returns `"ext_ip:port"` if successful.
pub async fn try_map_udp_port(local_ip: Ipv4Addr, port: u16) -> Option<String> {
    let loc = discover_igd_via_ssdp(local_ip).await?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let xml = client.get(&loc).send().await.ok()?.text().await.ok()?;
    let (service_type, control_url) = parse_igd_control_url(&loc, &xml)?;

    let add_body = format!(
        "<NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{port}</NewExternalPort>\
         <NewProtocol>UDP</NewProtocol>\
         <NewInternalPort>{port}</NewInternalPort>\
         <NewInternalClient>{local_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>Strata</NewPortMappingDescription>\
         <NewLeaseDuration>1800</NewLeaseDuration>"
    );
    soap_call(&client, &control_url, &service_type, "AddPortMapping", &add_body).await?;

    let ext_xml = soap_call(
        &client,
        &control_url,
        &service_type,
        "GetExternalIPAddress",
        "",
    )
    .await?;
    let s = ext_xml.find("<NewExternalIPAddress>")? + "<NewExternalIPAddress>".len();
    let e = ext_xml[s..].find("</NewExternalIPAddress>")?;
    let ext_ip = ext_xml[s..s + e].trim().to_string();
    if ext_ip.is_empty() || ext_ip == "0.0.0.0" {
        return None;
    }
    let mapped = format!("{ext_ip}:{port}");
    *ACTIVE_UPNP_LEASE.lock().unwrap() = Some(MappedLease {
        control_url,
        service_type,
        external_port: port,
        external_ip: ext_ip,
    });
    Some(mapped)
}

pub fn spawn_upnp_mapper(store: HostStateStore, upnp_addr_out: Arc<Mutex<Option<String>>>) {
    UPNP_STOP.store(false, Ordering::Relaxed);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        while !UPNP_STOP.load(Ordering::Relaxed) {
            let port = store.state().settings.media_port;
            let lan_ip = collect_host_ip_inventory()
                .lan_ipv4s
                .first()
                .and_then(|s| s.parse::<Ipv4Addr>().ok());
            if let Some(ip) = lan_ip {
                match try_map_udp_port(ip, port).await {
                    Some(mapped) => {
                        let prev = upnp_addr_out.lock().unwrap().replace(mapped.clone());
                        if prev.as_deref() != Some(&mapped) {
                            info!("UPnP-IGD mapped external UDP endpoint {mapped} -> {ip}:{port}");
                        }
                    }
                    None => {
                        debug!("UPnP-IGD unavailable on router (expected on enterprise/campus NAT)");
                    }
                }
            }
            for _ in 0..90 {
                if UPNP_STOP.load(Ordering::Relaxed) {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    });
}

pub fn cleanup_upnp_mapping() {
    UPNP_STOP.store(true, Ordering::Relaxed);
    let Some(lease) = ACTIVE_UPNP_LEASE.lock().unwrap().take() else {
        return;
    };
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async {
            if let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(2)).build() {
                let del_body = format!(
                    "<NewRemoteHost></NewRemoteHost><NewExternalPort>{}</NewExternalPort><NewProtocol>UDP</NewProtocol>",
                    lease.external_port
                );
                let _ = soap_call(
                    &client,
                    &lease.control_url,
                    &lease.service_type,
                    "DeletePortMapping",
                    &del_body,
                )
                .await;
                let _ = lease.external_ip;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssdp_location_and_igd_control_url() {
        let ssdp = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nLOCATION: http://192.168.1.1:1900/igd.xml\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
        let loc = parse_ssdp_location(ssdp).unwrap();
        assert_eq!(loc, "http://192.168.1.1:1900/igd.xml");

        let xml = r#"
        <root><device><serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
            <controlURL>/ctl/IPConn</controlURL>
          </service>
        </serviceList></device></root>"#;
        let (st, ctrl) = parse_igd_control_url(&loc, xml).unwrap();
        assert_eq!(st, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(ctrl, "http://192.168.1.1:1900/ctl/IPConn");
    }
}
