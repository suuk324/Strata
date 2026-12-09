use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use lumadesk_proto::signaling::mqtt311;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use super::hub::{remember_card, CardRecord, HubCommand, HubEvent};

const LEASE_MS: u64 = 45_000;

pub(super) struct Topics {
    root: String,
    device: String,
}

impl Topics {
    pub fn new(room: &str, device: &str) -> Self {
        Self {
            root: format!("strata/group/v1/{room}"),
            device: device.into(),
        }
    }

    fn topic(&self, kind: &str, id: &str) -> String {
        format!("{}/{kind}/{id}", self.root)
    }
}

pub(super) async fn connected<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    topics: &Topics,
    commands: &mut mpsc::Receiver<HubCommand>,
    pending_commands: &mut VecDeque<HubCommand>,
    events: &mpsc::Sender<HubEvent>,
    card: &mut Option<String>,
    handshaked: &mut bool,
) -> Result<bool> {
    let client_id = format!("strata-{:016x}", rand::random::<u64>());
    socket
        .send(Message::Binary(mqtt311::build_connect(&client_id)))
        .await?;
    let ack = tokio::time::timeout(Duration::from_secs(5), socket.next()).await?;
    ensure!(
        matches!(ack, Some(Ok(Message::Binary(bytes))) if bytes == [0x20, 2, 0, 0]),
        "MQTT CONNACK failed"
    );
    *handshaked = true;
    events.send(HubEvent::Connected).await?;
    for (index, topic) in [
        topics.topic("card", "+"),
        topics.topic("rtc", &topics.device),
    ]
    .into_iter()
    .enumerate()
    {
        socket
            .send(Message::Binary(mqtt311::build_subscribe(
                index as u16 + 1,
                &topic,
            )))
            .await?;
    }
    events.send(HubEvent::Cards { cards: Vec::new() }).await?;
    let mut online = HashMap::new();
    // Wait for both SUBACKs before draining outbound commands so immediate
    // Offer/Prepare bursts cannot race ahead of our `rtc/<device>` subscription.
    let mut subacked = [false, false];
    let suback_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while (!subacked[0] || !subacked[1]) && tokio::time::Instant::now() < suback_deadline {
        let rem = suback_deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, socket.next()).await {
            Ok(Some(Ok(Message::Binary(bytes)))) if bytes.len() <= 70_000 => {
                for pkt in mqtt311::parse_packets(&bytes) {
                    match pkt {
                        mqtt311::MqttPacket::SubAck { packet_id: 1 } => subacked[0] = true,
                        mqtt311::MqttPacket::SubAck { packet_id: 2 } => subacked[1] = true,
                        mqtt311::MqttPacket::Publish { topic, payload } => {
                            if let Some(event) = decode(topics, &topic, &payload, &mut online) {
                                events.send(event).await?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Some(Ok(Message::Ping(_)))) => socket.flush().await?,
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return Ok(false),
            Ok(Some(Err(err))) => return Err(err.into()),
            _ => break,
        }
    }
    while let Some(command) = pending_commands.pop_front() {
        if dispatch_command(&mut socket, topics, command, card).await? {
            return Ok(true);
        }
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    let mut leases = tokio::time::interval(Duration::from_secs(1));
    let mut awaiting_pong = false;
    loop {
        tokio::select! {
            _ = events.closed() => return Ok(false),
            _ = heartbeat.tick() => {
                ensure!(!awaiting_pong, "MQTT PINGRESP timeout");
                socket.send(Message::Binary(mqtt311::build_pingreq().to_vec())).await?;
                awaiting_pong = true;
                if let Some(ciphertext) = card {
                    publish_card(&mut socket, topics, ciphertext).await?;
                }
            }
            _ = leases.tick() => {
                let expired: Vec<_> = online.iter().filter_map(|(id, deadline)| {
                    (*deadline <= now_ms()).then(|| String::clone(id))
                }).collect();
                for device_id in expired {
                    online.remove(&device_id);
                    events.send(HubEvent::Presence { device_id, online: false }).await?;
                }
            }
            command = commands.recv() => match command {
                Some(command) => {
                    if dispatch_command(&mut socket, topics, command, card).await? {
                        return Ok(true);
                    }
                }
                None => return Ok(false),
            },
            message = socket.next() => match message.context("MQTT WebSocket ended")?? {
                Message::Binary(bytes) if bytes.len() <= 70_000 => {
                    for pkt in mqtt311::parse_packets(&bytes) {
                        match pkt {
                            mqtt311::MqttPacket::PingResp => awaiting_pong = false,
                            mqtt311::MqttPacket::Publish { topic, payload } => {
                                if let Some(event) = decode(topics, &topic, &payload, &mut online) {
                                    events.send(event).await?;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Message::Ping(_) => socket.flush().await?,
                Message::Close(_) => return Ok(false),
                _ => {}
            }
        }
    }
}

async fn dispatch_command<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    topics: &Topics,
    command: HubCommand,
    card: &mut Option<String>,
) -> Result<bool> {
    if matches!(command, HubCommand::Reconnect) {
        return Ok(true);
    }
    remember_card(&command, card);
    match command {
        HubCommand::UpsertCard { ciphertext } => publish_card(socket, topics, &ciphertext).await?,
        HubCommand::RemoveCard => {
            publish(socket, &topics.topic("card", &topics.device), b"", true).await?
        }
        HubCommand::RemoveCardTarget { device_id } => {
            ensure!(valid_id(&device_id), "invalid MQTT target");
            publish(socket, &topics.topic("card", &device_id), b"", true).await?;
        }
        HubCommand::RtcSignal {
            target_device_id,
            session_id,
            ciphertext,
        } => {
            let event = HubEvent::RtcSignal {
                device_id: topics.device.clone(),
                target_device_id,
                session_id,
                ciphertext,
            };
            if let HubEvent::RtcSignal {
                target_device_id, ..
            } = &event
            {
                ensure!(valid_id(target_device_id), "invalid MQTT target");
                publish(
                    socket,
                    &topics.topic("rtc", target_device_id),
                    &serde_json::to_vec(&event)?,
                    false,
                )
                .await?;
            }
        }
        HubCommand::Reconnect => unreachable!(),
    }
    Ok(false)
}

async fn publish_card<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    topics: &Topics,
    ciphertext: &str,
) -> Result<()> {
    let card = CardRecord {
        device_id: topics.device.clone(),
        ciphertext: ciphertext.into(),
        updated_at: now_ms(),
        online: true,
    };
    publish(
        socket,
        &topics.topic("card", &topics.device),
        &serde_json::to_vec(&card)?,
        true,
    )
    .await
}

async fn publish<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    topic: &str,
    data: &[u8],
    retain: bool,
) -> Result<()> {
    socket
        .send(Message::Binary(mqtt311::build_publish(topic, data, retain)))
        .await?;
    Ok(())
}

fn decode(
    topics: &Topics,
    topic: &str,
    payload: &[u8],
    online: &mut HashMap<String, u64>,
) -> Option<HubEvent> {
    let root = topic.strip_prefix(&topics.root)?.strip_prefix('/')?;
    let (kind, id) = root.split_once('/')?;
    if !valid_id(id) {
        return None;
    }
    match kind {
        "card" if id != topics.device && payload.is_empty() => {
            online.remove(id);
            Some(HubEvent::CardRemoved {
                device_id: id.into(),
            })
        }
        "card" if id != topics.device => {
            let mut card: CardRecord = serde_json::from_slice(payload).ok()?;
            if card.device_id != id {
                return None;
            }
            let now = now_ms();
            let deadline = card.updated_at.saturating_add(LEASE_MS).min(now + LEASE_MS);
            card.online = deadline > now;
            if card.online {
                online.insert(id.into(), deadline);
            }
            Some(HubEvent::CardUpdated(card))
        }
        "rtc" if id == topics.device => {
            let event = serde_json::from_slice(payload).ok()?;
            match &event {
                HubEvent::RtcSignal {
                    device_id,
                    target_device_id,
                    session_id,
                    ..
                } if target_device_id == id && valid_id(device_id) && valid_id(session_id) => {
                    Some(event)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mqtt_filters_topics_and_expires_retained_cards() {
        let topics = Topics::new("room", "host");
        let mut online = HashMap::new();
        let payload = serde_json::to_vec(&CardRecord {
            device_id: "client".into(),
            ciphertext: "encrypted".into(),
            updated_at: 1,
            online: true,
        })
        .unwrap();
        assert!(
            matches!(decode(&topics, &topics.topic("card", "client"), &payload, &mut online),
            Some(HubEvent::CardUpdated(card)) if !card.online)
        );
        assert!(online.is_empty());
        assert!(decode(
            &topics,
            &topics.topic("card", "other"),
            &payload,
            &mut online
        )
        .is_none());
        assert!(decode(
            &topics,
            "strata/group/v1/other/card/client",
            &payload,
            &mut online
        )
        .is_none());
        assert!(
            matches!(decode(&topics, &topics.topic("card", "client"), &[], &mut online),
            Some(HubEvent::CardRemoved { device_id }) if device_id == "client")
        );
    }

    #[tokio::test]
    async fn mqtt_reconnect_exits_socket_immediately_and_republishes_card() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_hdr_async;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        use tokio_tungstenite::tungstenite::http::HeaderValue;

        async fn accept_mqtt_ws(
            stream: tokio::net::TcpStream,
        ) -> WebSocketStream<tokio::net::TcpStream> {
            accept_hdr_async(stream, |_req: &Request, mut resp: Response| {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
                Ok(resp)
            })
            .await
            .unwrap()
        }

        async fn serve_mqtt_handshake(socket: &mut WebSocketStream<tokio::net::TcpStream>) {
            // Expect CONNECT
            let msg = socket.next().await.unwrap().unwrap();
            let Message::Binary(bytes) = msg else { panic!("expected binary CONNECT"); };
            assert_eq!(bytes[0], 0x10);
            socket.send(Message::Binary(vec![0x20, 2, 0, 0])).await.unwrap();

            // Subscribe x2 -> send SUBACK x2
            let mut sub_count = 0u16;
            while sub_count < 2 {
                let Some(Ok(Message::Binary(raw))) = socket.next().await else { break; };
                if raw.first().copied() == Some(0x82) {
                    let mut idx = 1usize;
                    while idx < raw.len() && (raw[idx] & 0x80) != 0 {
                        idx += 1;
                    }
                    idx += 1;
                    if idx + 2 <= raw.len() {
                        sub_count += 1;
                        socket
                            .send(Message::Binary(vec![0x90, 3, raw[idx], raw[idx + 1], 0]))
                            .await
                            .unwrap();
                    }
                }
            }
        }

        async fn expect_card_publish(
            socket: &mut WebSocketStream<tokio::net::TcpStream>,
            expected_topic: &str,
            expected_ciphertext: &str,
        ) {
            loop {
                let raw = match socket.next().await.unwrap().unwrap() {
                    Message::Binary(b) => b,
                    other => panic!("unexpected WS frame: {other:?}"),
                };
                for pkt in mqtt311::parse_packets(&raw) {
                    match pkt {
                        mqtt311::MqttPacket::Other(0xC0) => {
                            socket.send(Message::Binary(vec![0xD0, 0])).await.unwrap();
                        }
                        mqtt311::MqttPacket::Publish { topic, payload } => {
                            assert_eq!(topic, expected_topic);
                            let card: CardRecord = serde_json::from_slice(&payload).unwrap();
                            assert_eq!(card.ciphertext, expected_ciphertext);
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("ws://{}", listener.local_addr().unwrap());
            let room = "c".repeat(32);
            let card_topic = format!("strata/group/v1/{room}/card/host");
            let hub = super::super::hub::GroupHubClient::mqtt_for_test(endpoint, &room, "host");
            let (commands, rx) = mpsc::channel(8);
            let (tx, mut events) = mpsc::channel(8);
            let worker = tokio::spawn(hub.run(rx, tx));

            let (stream1, _) = listener.accept().await.unwrap();
            let mut socket1 = accept_mqtt_ws(stream1).await;
            serve_mqtt_handshake(&mut socket1).await;
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Cards { .. }));

            commands
                .send(HubCommand::UpsertCard {
                    ciphertext: "mqtt-card-v1".into(),
                })
                .await
                .unwrap();
            expect_card_publish(&mut socket1, &card_topic, "mqtt-card-v1").await;

            let issued = tokio::time::Instant::now();
            commands.send(HubCommand::Reconnect).await.unwrap();
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Disconnected));
            // Old MQTT socket should terminate without receiving any serialized Reconnect message.
            while let Some(Ok(frame)) = socket1.next().await {
                if let Message::Binary(raw) = frame {
                    for pkt in mqtt311::parse_packets(&raw) {
                        assert!(
                            !matches!(pkt, mqtt311::MqttPacket::Publish { .. }),
                            "Reconnect must never be published over MQTT"
                        );
                    }
                }
            }

            let (stream2, _) = listener.accept().await.unwrap();
            assert!(
                issued.elapsed() < Duration::from_millis(400),
                "MQTT Reconnect should bypass 500ms backoff, took {:?}",
                issued.elapsed()
            );
            let mut socket2 = accept_mqtt_ws(stream2).await;
            serve_mqtt_handshake(&mut socket2).await;
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Connected));
            assert!(matches!(events.recv().await.unwrap(), HubEvent::Cards { .. }));
            expect_card_publish(&mut socket2, &card_topic, "mqtt-card-v1").await;

            drop(commands);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }
}
