//! Pure-Rust Zero-Config UPnP-IGD & RFC 6886 NAT-PMP Port Mapper (Parsec-style 1-RTT WAN).
//! Runs silently over the physical LAN adapter; maps external UDP `media_port` -> local `media_port`
//! on supporting home routers and cleans up gracefully on host shutdown.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info, warn};

use crate::discovery::collect_host_ip_inventory;
use crate::state::HostStateStore;

#[derive(Debug, Clone)]
struct MappedLease {
    control_url: String,
    service_type: String,
    external_port: u16,
}

static ACTIVE_UPNP_LEASE: Mutex<Option<MappedLease>> = Mutex::new(None);
static UPNP_MAPPING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static UPNP_STOP: AtomicBool = AtomicBool::new(false);
static UPNP_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Immediately wakes the background UPnP mapper loop when the user toggles `upnp_enabled`.
pub fn notify_upnp_setting_changed() {
    UPNP_WAKE.notify_waiters();
}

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
    let lease = MappedLease {
        control_url,
        service_type,
        external_port: port,
    };
    add_udp_mapping(&client, &lease, local_ip).await?;
    if UPNP_STOP.load(Ordering::Acquire) {
        return None;
    }

    let ext_xml = soap_call(
        &client,
        &lease.control_url,
        &lease.service_type,
        "GetExternalIPAddress",
        "",
    )
    .await?;
    let s = ext_xml.find("<NewExternalIPAddress>")? + "<NewExternalIPAddress>".len();
    let e = ext_xml[s..].find("</NewExternalIPAddress>")?;
    let ext_ip = ext_xml[s..s + e].trim();
    if ext_ip.is_empty() || ext_ip == "0.0.0.0" {
        return None;
    }
    Some(format!("{ext_ip}:{port}"))
}

async fn add_udp_mapping(
    client: &reqwest::Client,
    lease: &MappedLease,
    local_ip: Ipv4Addr,
) -> Option<()> {
    let _mapping = UPNP_MAPPING.lock().await;
    if UPNP_STOP.load(Ordering::Acquire) {
        return None;
    }
    let port = lease.external_port;
    let add_body = udp_mapping_body(port, local_ip);
    soap_call(
        client,
        &lease.control_url,
        &lease.service_type,
        "AddPortMapping",
        &add_body,
    )
    .await?;
    // Keep the confirmed lease even if the next external-IP lookup cannot finish.
    *ACTIVE_UPNP_LEASE.lock().unwrap() = Some(lease.clone());
    Some(())
}

pub fn spawn_upnp_mapper(store: HostStateStore, upnp_addr_out: Arc<Mutex<Option<String>>>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        while !UPNP_STOP.load(Ordering::Relaxed) {
            let settings = store.settings();
            if !settings.upnp_enabled {
                *upnp_addr_out.lock().unwrap() = None;
                let existing = {
                    let _mapping = UPNP_MAPPING.lock().await;
                    ACTIVE_UPNP_LEASE.lock().unwrap().take()
                };
                if let Some(lease) = existing {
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
                        info!("UPnP-IGD port mapping revoked immediately on user toggle");
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                    _ = UPNP_WAKE.notified() => {}
                }
                continue;
            }
            let port = settings.media_port;
            let lan_ip = collect_host_ip_inventory()
                .lan_ipv4s
                .first()
                .and_then(|s| s.parse::<Ipv4Addr>().ok());
            if let Some(ip) = lan_ip {
                match try_map_udp_port(ip, port).await {
                    Some(mapped) if !UPNP_STOP.load(Ordering::Acquire) && store.settings().upnp_enabled => {
                        let prev = upnp_addr_out.lock().unwrap().replace(mapped.clone());
                        if prev.as_deref() != Some(&mapped) {
                            info!("UPnP-IGD mapped external UDP endpoint {mapped} -> {ip}:{port}");
                        }
                    }
                    Some(_) => continue,
                    None => {
                        debug!("UPnP-IGD unavailable on router (expected on enterprise/campus NAT)");
                    }
                }
            }
            for _ in 0..90 {
                if UPNP_STOP.load(Ordering::Relaxed) {
                    return;
                }
                if !store.settings().upnp_enabled {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    _ = UPNP_WAKE.notified() => break,
                }
            }
        }
    });
}

pub fn cleanup_upnp_mapping() {
    UPNP_STOP.store(true, Ordering::Release);
    // Keep the host runtime alive while an in-flight Add settles and deletion finishes.
    let completed = std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return false;
        };
        rt.block_on(async {
            // The add request has its own three-second HTTP deadline.
            let Ok(_mapping) = tokio::time::timeout(Duration::from_secs(4), UPNP_MAPPING.lock()).await else {
                return false;
            };
            let Some(lease) = ACTIVE_UPNP_LEASE.lock().unwrap().take() else {
                return true;
            };
            let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(2)).build() else {
                return false;
            };
            let del_body = format!(
                "<NewRemoteHost></NewRemoteHost><NewExternalPort>{}</NewExternalPort><NewProtocol>UDP</NewProtocol>",
                lease.external_port
            );
            soap_call(
                &client,
                &lease.control_url,
                &lease.service_type,
                "DeletePortMapping",
                &del_body,
            )
            .await
            .is_some()
        })
    })
    .join();
    if !matches!(completed, Ok(true)) {
        warn!("Router did not confirm UPnP mapping removal before exit");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    async fn read_router_request(listener: &TcpListener) -> (TcpStream, String, String) {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap();
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).await.unwrap();
        (reader.into_inner(), headers, String::from_utf8(bytes).unwrap())
    }

    async fn respond_ok(mut connection: TcpStream) {
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    }

    async fn confirm_delete(listener: &TcpListener, mut cleanup: tokio::task::JoinHandle<()>) {
        let (connection, headers, body) = read_router_request(listener).await;
        assert!(headers.contains("#DeletePortMapping"));
        assert!(body.contains("<NewExternalPort>47990</NewExternalPort>"));
        assert!(body.contains("<NewProtocol>UDP</NewProtocol>"));
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut cleanup).await.is_err(),
            "cleanup returned before the router replied to DeletePortMapping"
        );
        respond_ok(connection).await;
        cleanup.await.unwrap();
        assert!(ACTIVE_UPNP_LEASE.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn cleanup_waits_for_router_delete_reply() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let lease = MappedLease {
            control_url: format!("http://{endpoint}/control"),
            service_type: "urn:schemas-upnp-org:service:WANIPConnection:1".into(),
            external_port: 47990,
        };
        *ACTIVE_UPNP_LEASE.lock().unwrap() = Some(lease.clone());
        confirm_delete(&listener, tokio::task::spawn_blocking(cleanup_upnp_mapping)).await;

        // In the same fixture, exit while the router still owes the Add response.
        UPNP_STOP.store(false, Ordering::Release);
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let add_client = client.clone();
        let add_lease = lease.clone();
        let add = tokio::spawn(async move {
            add_udp_mapping(&add_client, &add_lease, Ipv4Addr::LOCALHOST).await
        });
        let (connection, headers, body) = read_router_request(&listener).await;
        assert!(headers.contains("#AddPortMapping"));
        assert!(body.contains("<NewExternalPort>47990</NewExternalPort>"));

        let mut cleanup = tokio::task::spawn_blocking(cleanup_upnp_mapping);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut cleanup).await.is_err(),
            "cleanup did not wait for the in-flight add"
        );
        respond_ok(connection).await;
        assert_eq!(add.await.unwrap(), Some(()));
        confirm_delete(&listener, cleanup).await;
        assert_eq!(
            add_udp_mapping(&client, &lease, Ipv4Addr::LOCALHOST).await,
            None,
            "mapping restarted during shutdown"
        );
    }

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

fn udp_mapping_body(port: u16, local_ip: Ipv4Addr) -> String {
    format!(
        "<NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{port}</NewExternalPort>\
         <NewProtocol>UDP</NewProtocol>\
         <NewInternalPort>{port}</NewInternalPort>\
         <NewInternalClient>{local_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>Strata</NewPortMappingDescription>\
         <NewLeaseDuration>1800</NewLeaseDuration>"
    )
}

/// A v5 attempt uses a private UDP endpoint, so the legacy listener's public
/// mapping cannot be advertised as one of its candidates.
pub struct SessionUdpLease {
    pub endpoint: std::net::SocketAddrV4,
    lease: MappedLease,
    client: reqwest::Client,
}

pub async fn map_session_udp(local_ip: Ipv4Addr, port: u16, public_ip: Ipv4Addr) -> Option<SessionUdpLease> {
    let mut lease = ACTIVE_UPNP_LEASE.lock().unwrap().clone()?;
    if lease.external_port == port || UPNP_STOP.load(Ordering::Acquire) {
        return None;
    }
    lease.external_port = port;
    let client = reqwest::Client::builder().timeout(Duration::from_millis(400)).build().ok()?;
    let body = udp_mapping_body(port, local_ip);
    soap_call(&client, &lease.control_url, &lease.service_type, "AddPortMapping", &body).await?;
    Some(SessionUdpLease { endpoint: std::net::SocketAddrV4::new(public_ip, port), lease, client })
}

impl Drop for SessionUdpLease {
    fn drop(&mut self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let lease = self.lease.clone();
            runtime.spawn(async move {
                let body = format!("<NewRemoteHost></NewRemoteHost><NewExternalPort>{}</NewExternalPort><NewProtocol>UDP</NewProtocol>", lease.external_port);
                let _ = soap_call(&client, &lease.control_url, &lease.service_type, "DeletePortMapping", &body).await;
            });
        }
    }
}
