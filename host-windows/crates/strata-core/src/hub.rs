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
    Disconnected,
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
            let Ok(mut request) = self.endpoint.as_str().into_client_request() else {
                return;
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
            if let Ok(Ok((socket, _))) = connection {
                let connected_at = tokio::time::Instant::now();
                let reconnect_requested = if let Some(topics) = &self.mqtt {
                    matches!(
                        super::mqtt::connected(
                            socket,
                            topics,
                            &mut commands,
                            &mut pending_commands,
                            &events,
                            &mut card,
                        )
                        .await,
                        Ok(true)
                    )
                } else {
                    self.connected(
                        socket,
                        &mut commands,
                        &mut pending_commands,
                        &events,
                        &mut card,
                    )
                    .await
                };
                if commands.is_closed() || events.is_closed() {
                    return;
                }
                if events.send(HubEvent::Disconnected).await.is_err() {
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
            assert_eq!(command_from(&mut socket2).await, expected);

            // Verify Reconnect during a longer backoff sleep (1000ms) breaks sleep immediately.
            drop(socket2);
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            let (stream3, _) = listener.accept().await.unwrap();
            let socket3 = accept_async(stream3).await.unwrap();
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
            assert_eq!(command_from(&mut socket4).await, expected);

            drop(commands);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }
}
