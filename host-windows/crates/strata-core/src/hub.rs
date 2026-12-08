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
            let connection = tokio::select! {
                result = connect => result,
                _ = events.closed() => return,
            };
            if let Ok(Ok((socket, _))) = connection {
                let connected_at = tokio::time::Instant::now();
                if let Some(topics) = &self.mqtt {
                    let _ =
                        super::mqtt::connected(socket, topics, &mut commands, &events, &mut card)
                            .await;
                } else {
                    self.connected(socket, &mut commands, &events, &mut card)
                        .await;
                }
                if commands.is_closed() || events.is_closed() {
                    return;
                }
                if events.send(HubEvent::Disconnected).await.is_err() {
                    return;
                }
                if connected_at.elapsed() >= maximum {
                    delay = minimum;
                }
            }
            let sleep = tokio::time::sleep(delay);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = &mut sleep => break,
                    _ = events.closed() => return,
                    command = commands.recv() => match command {
                        Some(command) => remember_card(&command, &mut card),
                        None => return,
                    }
                }
            }
            delay = (delay * 2).min(maximum);
        }
    }

    async fn connected<S>(
        &self,
        mut socket: tokio_tungstenite::WebSocketStream<S>,
        commands: &mut mpsc::Receiver<HubCommand>,
        events: &mpsc::Sender<HubEvent>,
        card: &mut Option<String>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        if let Some(ciphertext) = card {
            let command = HubCommand::UpsertCard {
                ciphertext: ciphertext.clone(),
            };
            if send(&mut socket, &command).await.is_err() {
                return;
            }
        }
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(20),
            Duration::from_secs(20),
        );
        let mut awaiting_pong = false;
        loop {
            tokio::select! {
                _ = events.closed() => return,
                _ = heartbeat.tick() => {
                    if awaiting_pong || socket.send(Message::Ping(Vec::new())).await.is_err() {
                        return;
                    }
                    awaiting_pong = true;
                }
                command = commands.recv() => {
                    let Some(command) = command else { return };
                    remember_card(&command, card);
                    if send(&mut socket, &command).await.is_err() {
                        return;
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(event) = serde_json::from_str(&text) {
                            if events.send(event).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Pong(_))) => awaiting_pong = false,
                    Some(Ok(Message::Ping(_))) => {
                        if socket.flush().await.is_err() { return; }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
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
        HubCommand::RemoveCardTarget { .. } | HubCommand::RtcSignal { .. } => {}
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
}
