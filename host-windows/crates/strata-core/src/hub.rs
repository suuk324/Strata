use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderValue, Uri},
    Message,
};

pub struct GroupHubClient {
    endpoint: String,
    mqtt: Option<super::mqtt::Topics>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CardRecord {
    pub device_id: String,
    pub ciphertext: String,
    pub updated_at: u64,
    pub online: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubEvent {
    Cards {
        cards: Vec<CardRecord>,
    },
    CardUpdated(CardRecord),
    CardRemoved {
        device_id: String,
    },
    Presence {
        device_id: String,
        online: bool,
    },
    RtcSignal {
        device_id: String,
        target_device_id: String,
        session_id: String,
        ciphertext: String,
    },
    #[serde(skip)]
    Connected,
    #[serde(skip)]
    ConnectError {
        detail: String,
    },
    #[serde(skip)]
    Disconnected,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkerProbeResult {
    pub ok: bool,
    pub mode: String,
    pub worker: String,
    pub rtt_ms: Option<f64>,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubCommand {
    UpsertCard {
        ciphertext: String,
    },
    RemoveCard,
    #[serde(rename = "remove_card")]
    RemoveCardTarget {
        device_id: String,
    },
    RtcSignal {
        target_device_id: String,
        session_id: String,
        ciphertext: String,
    },
    #[serde(skip)]
    Reconnect,
}

#[derive(Clone, Copy)]
pub enum Role {
    Host,
    Client,
}

impl GroupHubClient {
    pub fn new(worker: &str, room: &str, device: &str, role: Role) -> Result<Self> {
        ensure!(
            room.len() == 32
                && room
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid room ID"
        );
        ensure!(
            (1..=128).contains(&device.len())
                && device
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "invalid device ID"
        );
        if worker.trim().is_empty() {
            return Ok(Self {
                endpoint: "wss://broker-cn.emqx.io:8084/mqtt".into(),
                mqtt: Some(super::mqtt::Topics::new(room, device)),
            });
        }
        let worker: Uri = worker.trim().parse().context("invalid Worker URL")?;
        let authority = worker.authority().context("Worker URL has no host")?;
        ensure!(
            !authority.as_str().contains('@') && worker.path() == "/" && worker.query().is_none(),
            "Worker URL must be an origin"
        );
        let scheme = match worker.scheme_str() {
            Some("https" | "wss") => "wss",
            Some("http" | "ws")
                if matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]") =>
            {
                "ws"
            }
            _ => anyhow::bail!("Worker URL must use TLS"),
        };
        let role = match role {
            Role::Host => "host",
            Role::Client => "client",
        };
        Ok(Self {
            endpoint: format!("{scheme}://{authority}/group/{room}?device_id={device}&role={role}"),
            mqtt: None,
        })
    }

    #[cfg(test)]
    pub(super) fn mqtt_for_test(endpoint: String, room: &str, device: &str) -> Self {
        Self {
            endpoint,
            mqtt: Some(super::mqtt::Topics::new(room, device)),
        }
    }

    #[allow(deprecated)] // Use the workspace's ring provider without a process-global TLS default.
    fn tls_config() -> Arc<rustls::ClientConfig> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring supports default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Arc::new(config)
    }

    pub async fn run(
        self,
        mut commands: mpsc::Receiver<HubCommand>,
        events: mpsc::Sender<HubEvent>,
    ) {
        let minimum = Duration::from_millis(500);
        let maximum = Duration::from_secs(30);
        let mut delay = minimum;
        let mut card = None;
        let mut pending_commands = VecDeque::new();
        let tls = Self::tls_config();
        loop {
            let mut request = match self.endpoint.as_str().into_client_request() {
                Ok(req) => req,
                Err(err) => {
                    let _ = events
                        .send(HubEvent::ConnectError {
                            detail: format_connect_error(&err.into(), &self.endpoint),
                        })
                        .await;
                    return;
                }
            };
            if self.mqtt.is_some() {
                request
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
            }
            let connect = tokio::time::timeout(
                Duration::from_secs(10),
                tokio_tungstenite::connect_async_tls_with_config(
                    request,
                    None,
                    false,
                    Some(tokio_tungstenite::Connector::Rustls(tls.clone())),
                ),
            );
            tokio::pin!(connect);
            let mut reconnect_during_connect = false;
            let connection = loop {
                tokio::select! {
                    result = &mut connect => break Some(result),
                    _ = events.closed() => return,
                    command = commands.recv() => match command {
                        Some(HubCommand::Reconnect) => {
                            reconnect_during_connect = true;
                            break None;
                        }
                        Some(command) => {
                            remember_card(&command, &mut card);
                            if !matches!(command, HubCommand::UpsertCard { .. } | HubCommand::RemoveCard) {
                                if pending_commands.len() >= 64 {
                                    pending_commands.pop_front();
                                }
                                pending_commands.push_back(command);
                            }
                        }
                        None => return,
                    }
                }
            };
            if reconnect_during_connect {
                delay = minimum;
                continue;
            }
            let Some(connection) = connection else {
                continue;
            };
            match connection {
                Ok(Ok((socket, _))) => {
                    let connected_at = tokio::time::Instant::now();
                    let mut handshaked = false;
                    let (reconnect_requested, post_err) = if let Some(topics) = &self.mqtt {
                        match super::mqtt::connected(
                            socket,
                            topics,
                            &mut commands,
                            &mut pending_commands,
                            &events,
                            &mut card,
                            &mut handshaked,
                        )
                        .await
                        {
                            Ok(reconnect) => (reconnect, None),
                            Err(err) => (false, Some(err)),
                        }
                    } else {
                        (
                            self.connected(
                                socket,
                                &mut commands,
                                &mut pending_commands,
                                &events,
                                &mut card,
                            )
                            .await,
                            None,
                        )
                    };
                    if commands.is_closed() || events.is_closed() {
                        return;
                    }
                    if let Some(err) = post_err.filter(|_| !handshaked) {
                        if events
                            .send(HubEvent::ConnectError {
                                detail: format!("内置加密信令握手失败：{err}"),
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    } else if events.send(HubEvent::Disconnected).await.is_err() {
                        return;
                    }
                    if reconnect_requested {
                        delay = minimum;
                        continue;
                    }
                    if connected_at.elapsed() >= maximum {
                        delay = minimum;
                    }
                }
                Ok(Err(err)) => {
                    if events
                        .send(HubEvent::ConnectError {
                            detail: format_connect_error(&err, &self.endpoint),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {
                    if events
                        .send(HubEvent::ConnectError {
                            detail: format_timeout_error(&self.endpoint, 10),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            let mut reconnect_now = false;
            let sleep = tokio::time::sleep(delay);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = &mut sleep => break,
                    _ = events.closed() => return,
                    command = commands.recv() => match command {
                        Some(HubCommand::Reconnect) => {
                            reconnect_now = true;
                            break;
                        }
                        Some(command) => {
                            remember_card(&command, &mut card);
                            if !matches!(command, HubCommand::UpsertCard { .. } | HubCommand::RemoveCard) {
                                if pending_commands.len() >= 64 {
                                    pending_commands.pop_front();
                                }
                                pending_commands.push_back(command);
                            }
                        }
                        None => return,
                    }
                }
            }
            delay = if reconnect_now {
                minimum
            } else {
                (delay * 2).min(maximum)
            };
        }
    }

    async fn connected<S>(
        &self,
        mut socket: tokio_tungstenite::WebSocketStream<S>,
        commands: &mut mpsc::Receiver<HubCommand>,
        pending_commands: &mut VecDeque<HubCommand>,
        events: &mpsc::Sender<HubEvent>,
        card: &mut Option<String>,
    ) -> bool
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        if events.send(HubEvent::Connected).await.is_err() {
            return false;
        }
        if let Some(ciphertext) = card {
            let command = HubCommand::UpsertCard {
                ciphertext: ciphertext.clone(),
            };
            if send(&mut socket, &command).await.is_err() {
                return false;
            }
        }
        while let Some(command) = pending_commands.pop_front() {
            if matches!(command, HubCommand::Reconnect) {
                return true;
            }
            if send(&mut socket, &command).await.is_err() {
                return false;
            }
        }
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(20),
            Duration::from_secs(20),
        );
        let mut awaiting_pong = false;
        loop {
            tokio::select! {
                _ = events.closed() => return false,
                _ = heartbeat.tick() => {
                    if awaiting_pong || socket.send(Message::Ping(Vec::new())).await.is_err() {
                        return false;
                    }
                    awaiting_pong = true;
                }
                command = commands.recv() => {
                    let Some(command) = command else { return false };
                    if matches!(command, HubCommand::Reconnect) {
                        return true;
                    }
                    remember_card(&command, card);
                    if send(&mut socket, &command).await.is_err() {
                        return false;
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(event) = serde_json::from_str(&text) {
                            if events.send(event).await.is_err() {
                                return false;
                            }
                        }
                    }
                    Some(Ok(Message::Pong(_))) => awaiting_pong = false,
                    Some(Ok(Message::Ping(_))) => {
                        if socket.flush().await.is_err() { return false; }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return false,
                    _ => {}
                }
            }
        }
    }
}

pub(super) fn remember_card(command: &HubCommand, card: &mut Option<String>) {
    match command {
        HubCommand::UpsertCard { ciphertext } => *card = Some(ciphertext.clone()),
        HubCommand::RemoveCard => *card = None,
        HubCommand::RemoveCardTarget { .. }
        | HubCommand::RtcSignal { .. }
        | HubCommand::Reconnect => {}
    }
}

async fn send<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    command: &HubCommand,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    socket
        .send(Message::Text(serde_json::to_string(command)?))
        .await?;
    Ok(())
}

const PROBE_DUMMY_ROOM: &str = "00000000000000000000000000000000";
const PROBE_DEVICE_ID: &str = "strata-probe";

fn normalize_worker_url(raw: &str) -> String {
    lumadesk_proto::signaling::sanitize_worker_url(raw)
        .trim_end_matches('/')
        .to_string()
}

fn extract_host(raw: &str) -> Option<String> {
    if let Ok(uri) = raw.trim().parse::<Uri>() {
        if let Some(host) = uri.host() {
            return Some(host.to_ascii_lowercase());
        }
    }
    let without_scheme = raw
        .trim()
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw.trim());
    let authority = without_scheme.split(['/', '?', '#']).next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']')?.0
    } else {
        authority.split(':').next()?
    };
    Some(host.to_ascii_lowercase())
}

fn is_workers_dev_host(endpoint_or_url: &str) -> bool {
    extract_host(endpoint_or_url).is_some_and(|h| h.ends_with(".workers.dev"))
}

fn with_workers_dev_hint(mut msg: String, endpoint_or_url: &str) -> String {
    if is_workers_dev_host(endpoint_or_url) {
        msg.push_str("（国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名）");
    }
    msg
}

pub(crate) fn format_connect_error(
    err: &tokio_tungstenite::tungstenite::Error,
    endpoint: &str,
) -> String {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let base = match err {
        WsError::Url(e) => format!("Worker 地址格式无效：{e}"),
        WsError::HttpFormat(e) => format!("HTTP 请求格式无效：{e}"),
        WsError::Http(resp) => {
            format!("HTTP 握手被拒绝（状态码 {}）", resp.status().as_u16())
        }
        WsError::Tls(e) => format!("TLS/WebSocket 握手失败：{e}"),
        WsError::Protocol(e) => format!("WebSocket 协议握手失败：{e}"),
        WsError::Io(io_err) => {
            let lower = io_err.to_string().to_ascii_lowercase();
            if lower.contains("lookup")
                || lower.contains("no such host")
                || lower.contains("name or service not known")
                || lower.contains("nodename nor servname")
                || lower.contains("getaddrinfo")
                || lower.contains("未知")
                || lower.contains("dns")
            {
                "DNS 解析失败或域名被阻断".to_string()
            } else if io_err.kind() == std::io::ErrorKind::TimedOut {
                "网络连接超时".to_string()
            } else if io_err.kind() == std::io::ErrorKind::ConnectionRefused {
                "目标主机拒绝连接（端口不可达或服务未启动）".to_string()
            } else if matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::UnexpectedEof
            ) {
                "TLS/WebSocket 握手被重置或连接中断".to_string()
            } else {
                format!("网络 IO 错误：{io_err}")
            }
        }
        other => format!("WebSocket 连接失败：{other}"),
    };
    with_workers_dev_hint(base, endpoint)
}

fn format_timeout_error(endpoint: &str, secs: u64) -> String {
    with_workers_dev_hint(
        format!("连接超时（{secs} 秒内未完成握手）"),
        endpoint,
    )
}

fn format_worker_url_error(err: &anyhow::Error, worker: &str) -> String {
    let raw = err.to_string();
    let reason = if raw.contains("must be an origin") {
        "Worker 地址只能填写根域名（例如 https://example.com，不能带路径或查询参数）"
    } else if raw.contains("must use TLS") {
        "Worker 地址必须使用 https:// 或 wss://（仅本机调试支持 http://localhost / 127.0.0.1）"
    } else if raw.contains("no host") {
        "Worker 地址缺少有效域名或主机"
    } else {
        raw.as_str()
    };
    with_workers_dev_hint(format!("Worker 地址格式无效：{reason}"), worker)
}

/// Probes connectivity to either a custom Cloudflare Worker or the built-in EMQX E2EE broker
/// within a strict 6-second timeout.
pub async fn probe_worker_connectivity(raw_worker: &str) -> WorkerProbeResult {
    let worker = normalize_worker_url(raw_worker);
    let is_custom = !worker.is_empty();
    let mode = if is_custom {
        "custom_worker".to_string()
    } else {
        "emqx_default".to_string()
    };

    let hub = match GroupHubClient::new(&worker, PROBE_DUMMY_ROOM, PROBE_DEVICE_ID, Role::Client) {
        Ok(hub) => hub,
        Err(err) => {
            return WorkerProbeResult {
                ok: false,
                mode,
                worker: worker.clone(),
                rtt_ms: None,
                message: format_worker_url_error(&err, &worker),
            };
        }
    };

    let endpoint = hub.endpoint.clone();
    let is_mqtt = hub.mqtt.is_some();
    let mut request = match endpoint.as_str().into_client_request() {
        Ok(req) => req,
        Err(err) => {
            return WorkerProbeResult {
                ok: false,
                mode,
                worker,
                rtt_ms: None,
                message: with_workers_dev_hint(format!("Worker 地址格式无效：{err}"), &endpoint),
            };
        }
    };
    if is_mqtt {
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
    }

    let started = std::time::Instant::now();
    let tls = GroupHubClient::tls_config();
    let probe_fut = async {
        let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            request,
            None,
            false,
            Some(tokio_tungstenite::Connector::Rustls(tls)),
        )
        .await
        .map_err(|err| format_connect_error(&err, &endpoint))?;

        if is_mqtt {
            let client_id = format!("strata-probe-{:016x}", rand::random::<u64>());
            socket
                .send(Message::Binary(
                    lumadesk_proto::signaling::mqtt311::build_connect(&client_id),
                ))
                .await
                .map_err(|err| format!("发送 MQTT CONNECT 失败：{err}"))?;
            loop {
                match socket.next().await {
                    Some(Ok(Message::Binary(bytes))) => {
                        if bytes == [0x20, 2, 0, 0] {
                            let _ = socket.close(None).await;
                            return Ok(());
                        }
                        let _ = socket.close(None).await;
                        return Err("内置加密信令（EMQX）返回异常 CONNACK".to_string());
                    }
                    Some(Ok(Message::Ping(_))) => {
                        let _ = socket.flush().await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        return Err("内置加密信令（EMQX）在握手完成前关闭了连接".to_string());
                    }
                    Some(Err(err)) => {
                        return Err(format!("内置加密信令（EMQX）读取失败：{err}"));
                    }
                    _ => {}
                }
            }
        } else {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(text))) => {
                        if matches!(
                            serde_json::from_str::<HubEvent>(&text),
                            Ok(HubEvent::Cards { .. })
                        ) {
                            let _ = socket.close(None).await;
                            return Ok(());
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        let _ = socket.flush().await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        return Err(with_workers_dev_hint(
                            "自建 Worker 未返回预期的设备空间 cards 帧即关闭了连接".to_string(),
                            &endpoint,
                        ));
                    }
                    Some(Err(err)) => {
                        return Err(format_connect_error(&err, &endpoint));
                    }
                    _ => {}
                }
            }
        }
    };

    match tokio::time::timeout(Duration::from_secs(6), probe_fut).await {
        Ok(Ok(())) => {
            let raw_ms = started.elapsed().as_secs_f64() * 1000.0;
            let rtt_ms = (raw_ms * 10.0).round() / 10.0;
            let rtt_int = raw_ms.round() as u64;
            let message = if is_custom {
                format!("自建 Worker 连通正常（WebSocket 握手 {rtt_int}ms）")
            } else {
                format!("内置加密信令（EMQX）连通正常（MQTT 握手 {rtt_int}ms）")
            };
            WorkerProbeResult {
                ok: true,
                mode,
                worker,
                rtt_ms: Some(rtt_ms),
                message,
            }
        }
        Ok(Err(message)) => WorkerProbeResult {
            ok: false,
            mode,
            worker,
            rtt_ms: None,
            message,
        },
        Err(_) => WorkerProbeResult {
            ok: false,
            mode,
            worker,
            rtt_ms: None,
            message: format_timeout_error(&endpoint, 6),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{accept_async, WebSocketStream};

    async fn command_from(socket: &mut WebSocketStream<TcpStream>) -> serde_json::Value {
        let message = socket.next().await.unwrap().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn sends_card_and_republishes_after_reconnect() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let hub = GroupHubClient::new(&endpoint, &"a".repeat(32), "host", Role::Host).unwrap();
            let (commands, rx) = mpsc::channel(8);
            let (tx, mut events) = mpsc::channel(8);
            let worker = tokio::spawn(hub.run(rx, tx));
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            socket.send(Message::Text(r#"{"type":"cards","cards":[]}"#.into())).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Cards { cards } if cards.is_empty()));
            commands.send(HubCommand::UpsertCard { ciphertext: "encrypted".into() }).await.unwrap();
            let expected = serde_json::json!({"type":"upsert_card","ciphertext":"encrypted"});
            assert_eq!(command_from(&mut socket).await, expected);

            drop(socket);
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            assert_eq!(command_from(&mut socket).await, expected);
            commands.send(HubCommand::RemoveCard).await.unwrap();
            assert_eq!(command_from(&mut socket).await, serde_json::json!({"type":"remove_card"}));
            drop(commands);
            worker.await.unwrap();
        }).await.unwrap();
    }

    #[test]
    fn selects_mqtt_only_without_worker_url() {
        let room = "a".repeat(32);
        assert!(GroupHubClient::new("", &room, "host", Role::Host)
            .unwrap()
            .mqtt
            .is_some());
        assert!(
            GroupHubClient::new("https://example.org", &room, "host", Role::Host)
                .unwrap()
                .mqtt
                .is_none()
        );
        assert!(GroupHubClient::new("http://example.org", &room, "host", Role::Host).is_err());
    }

    #[test]
    fn reconnect_command_is_skipped_by_serde() {
        assert!(serde_json::to_string(&HubCommand::Reconnect).is_err());
    }

    #[tokio::test]
    async fn reconnect_command_disconnects_immediately_skips_backoff_and_republishes_card() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let hub = GroupHubClient::new(&endpoint, &"b".repeat(32), "host", Role::Host).unwrap();
            let (commands, rx) = mpsc::channel(8);
            let (tx, mut events) = mpsc::channel(8);
            let worker = tokio::spawn(hub.run(rx, tx));

            let (stream1, _) = listener.accept().await.unwrap();
            let mut socket1 = accept_async(stream1).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            commands
                .send(HubCommand::UpsertCard {
                    ciphertext: "card-v1".into(),
                })
                .await
                .unwrap();
            let expected = serde_json::json!({"type":"upsert_card","ciphertext":"card-v1"});
            assert_eq!(command_from(&mut socket1).await, expected);

            // Active reconnect must close socket1 without sending Reconnect JSON and reconnect immediately.
            let issued = tokio::time::Instant::now();
            commands.send(HubCommand::Reconnect).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            // Old socket should terminate without receiving serialized Reconnect.
            assert!(
                !matches!(socket1.next().await, Some(Ok(_))),
                "old socket should close without sending Reconnect payload"
            );

            let (stream2, _) = listener.accept().await.unwrap();
            assert!(
                issued.elapsed() < Duration::from_millis(400),
                "expected immediate reconnect without 500ms backoff, took {:?}",
                issued.elapsed()
            );
            let mut socket2 = accept_async(stream2).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            assert_eq!(command_from(&mut socket2).await, expected);

            // Verify Reconnect during a longer backoff sleep (1000ms) breaks sleep immediately.
            drop(socket2);
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            let (stream3, _) = listener.accept().await.unwrap();
            let socket3 = accept_async(stream3).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            drop(socket3);
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            // Now inside 1000ms backoff sleep: Reconnect must wake it immediately.
            let wake_at = tokio::time::Instant::now();
            commands.send(HubCommand::Reconnect).await.unwrap();
            let (stream4, _) = listener.accept().await.unwrap();
            assert!(
                wake_at.elapsed() < Duration::from_millis(400),
                "expected Reconnect to interrupt 1000ms backoff sleep, took {:?}",
                wake_at.elapsed()
            );
            let mut socket4 = accept_async(stream4).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            assert_eq!(command_from(&mut socket4).await, expected);

            drop(commands);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn hub_emits_connected_and_connect_error_events() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", dead.local_addr().unwrap());
            drop(dead);
            let hub = GroupHubClient::new(&endpoint, &"d".repeat(32), "host", Role::Host).unwrap();
            let (_commands, rx) = mpsc::channel(8);
            let (tx, mut events) = mpsc::channel(8);
            let worker = tokio::spawn(hub.run(rx, tx));

            let ev = events.recv().await.unwrap();
            assert!(
                matches!(ev, HubEvent::ConnectError { ref detail } if !detail.is_empty()),
                "expected HubEvent::ConnectError, got {ev:?}"
            );
            drop(events);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn probe_worker_connectivity_covers_mock_success_invalid_url_and_workers_dev_hint() {
        use tokio_tungstenite::accept_hdr_async;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_uri = Arc::new(std::sync::Mutex::new(String::new()));
        let captured_clone = captured_uri.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_hdr_async(stream, move |req: &Request, resp: Response| {
                *captured_clone.lock().unwrap() = req.uri().to_string();
                Ok(resp)
            })
            .await
            .unwrap();
            ws.send(Message::Text(r#"{"type":"cards","cards":[]}"#.into()))
                .await
                .unwrap();
            let _ = ws.next().await;
        });

        let ok_res = probe_worker_connectivity(&format!("http://{addr}/")).await;
        server.await.unwrap();
        assert!(ok_res.ok, "expected probe ok, got {ok_res:?}");
        assert_eq!(ok_res.mode, "custom_worker");
        assert_eq!(ok_res.worker, format!("http://{addr}"));
        assert!(ok_res.rtt_ms.is_some());
        assert!(ok_res.message.contains("连通正常"));
        assert_eq!(
            captured_uri.lock().unwrap().as_str(),
            "/group/00000000000000000000000000000000?device_id=strata-probe&role=client"
        );

        let bad_url = probe_worker_connectivity("http://example.org/bad").await;
        assert!(!bad_url.ok);
        assert_eq!(bad_url.mode, "custom_worker");
        assert!(bad_url.rtt_ms.is_none());
        assert!(bad_url.message.contains("Worker 地址格式无效"));

        let hint = format_connect_error(
            &tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out",
            )),
            "wss://demo.workers.dev/group/00000000000000000000000000000000?device_id=strata-probe&role=client",
        );
        assert!(
            hint.contains("国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名"),
            "missing workers.dev hint: {hint}"
        );

        let bad_workers_dev = probe_worker_connectivity("http://demo.workers.dev").await;
        assert!(!bad_workers_dev.ok);
        assert!(bad_workers_dev
            .message
            .contains("国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名"));
    }
}
