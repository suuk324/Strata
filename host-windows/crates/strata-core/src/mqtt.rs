use std::collections::HashMap;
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
    events: &mpsc::Sender<HubEvent>,
    card: &mut Option<String>,
) -> Result<()> {
    let client_id = format!("strata-{:016x}", rand::random::<u64>());
    socket
        .send(Message::Binary(mqtt311::build_connect(&client_id)))
        .await?;
    let ack = tokio::time::timeout(Duration::from_secs(5), socket.next()).await?;
    ensure!(
        matches!(ack, Some(Ok(Message::Binary(bytes))) if bytes == [0x20, 2, 0, 0]),
        "MQTT CONNACK failed"
    );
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
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return Ok(()),
            Ok(Some(Err(err))) => return Err(err.into()),
            _ => break,
        }
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    let mut leases = tokio::time::interval(Duration::from_secs(1));
    let mut awaiting_pong = false;
    loop {
        tokio::select! {
            _ = events.closed() => return Ok(()),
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
                    remember_card(&command, card);
                    match command {
                        HubCommand::UpsertCard { ciphertext } => publish_card(&mut socket, topics, &ciphertext).await?,
                        HubCommand::RemoveCard => publish(&mut socket, &topics.topic("card", &topics.device), b"", true).await?,
                        HubCommand::RemoveCardTarget { device_id } => {
                            ensure!(valid_id(&device_id), "invalid MQTT target");
                            publish(&mut socket, &topics.topic("card", &device_id), b"", true).await?;
                        }
                        HubCommand::RtcSignal { target_device_id, session_id, ciphertext } => {
                            let event = HubEvent::RtcSignal { device_id: topics.device.clone(), target_device_id, session_id, ciphertext };
                            if let HubEvent::RtcSignal { target_device_id, .. } = &event {
                                ensure!(valid_id(target_device_id), "invalid MQTT target");
                                publish(&mut socket, &topics.topic("rtc", target_device_id), &serde_json::to_vec(&event)?, false).await?;
                            }
                        }
                    }
                }
                None => return Ok(()),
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
                Message::Close(_) => return Ok(()),
                _ => {}
            }
        }
    }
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
}
