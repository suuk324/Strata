use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{http::Uri, Message};

pub async fn remove_group_card(worker: &str, room: &str, local: &str, target: &str) -> Result<()> {
    let identifier = |value: &str| (1..=128).contains(&value.len()) &&
        value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    ensure!(identifier(local) && identifier(target) && local != target, "目标设备 ID 无效");
    ensure!(room.len() == 32 && room.bytes().all(|byte| byte.is_ascii_hexdigit()), "设备组 ID 无效");
    let worker: Uri = worker.trim().parse().context("未配置支持踢出设备的 GroupHub Worker")?;
    let authority = worker.authority().context("Worker URL 缺少主机")?;
    ensure!(worker.path() == "/" && worker.query().is_none() && !authority.as_str().contains('@'), "Worker URL 必须为站点地址");
    let scheme = match worker.scheme_str() {
        Some("https" | "wss") => "wss",
        Some("http" | "ws") if matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]") => "ws",
        _ => anyhow::bail!("GroupHub Worker 必须使用 TLS"),
    };
    let endpoint = format!("{scheme}://{authority}/group/{room}?role=host&device_id={local}");
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut socket, _) = tokio_tungstenite::connect_async(endpoint).await?;
        socket.send(Message::Text(json!({"type":"remove_card", "device_id":target}).to_string())).await?;
        while let Some(frame) = socket.next().await {
            if let Message::Text(text) = frame? {
                if serde_json::from_str::<Value>(&text).is_ok_and(|value| {
                    value["type"] == "card_removed" && value["device_id"] == target
                }) {
                    let _ = socket.close(None).await;
                    return Ok(());
                }
            }
        }
        anyhow::bail!("GroupHub 未确认删除设备");
    }).await?
}
