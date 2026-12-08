use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use lumadesk_capture::enumerate_displays;
use lumadesk_net::dpapi::{protect_bytes_b64, unprotect_bytes_b64};
use lumadesk_net::server::HostServer;
use lumadesk_net::state::DeviceGroupConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{CardRecord, GroupHubClient, HubCommand, HubEvent, Role};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::group_session::HostSession;

#[derive(Clone, Deserialize, Serialize)]
struct DeviceCard {
    name: String,
    os: String,
    gpu: String,
    resolution: String,
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_code: Option<String>,
    #[serde(default)]
    identity_pub_b64: Option<String>,
    mac: Option<String>,
    allow_direct: bool,
}

#[derive(Clone, Serialize)]
struct Device {
    device_id: String,
    online: bool,
    card: DeviceCard,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Signal {
    Prepare,
    IceServers {
        servers: Vec<IceServer>,
    },
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    Candidate {
        candidate: String,
        sdp_mid: Option<String>,
        username_fragment: Option<String>,
    },
    Restart {
        sdp: String,
    },
    Close,
    Reject {
        message: String,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IceServer {
    urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    credential: Option<String>,
}

struct Viewer {
    peer: String,
    events: VecDeque<Signal>,
    touched: Instant,
}

#[derive(Default)]
struct Runtime {
    connected: bool,
    host_active: bool,
    commands: Option<mpsc::Sender<HubCommand>>,
    devices: HashMap<String, Device>,
    viewers: HashMap<String, Viewer>,
}

pub struct DeviceGroup {
    server: Arc<HostServer>,
    state: Mutex<Runtime>,
    reload: watch::Sender<u64>,
    disconnect: tokio::sync::Notify,
    configure: Mutex<()>,
}

impl DeviceGroup {
    pub fn new(server: Arc<HostServer>) -> Arc<Self> {
        Arc::new(Self {
            server,
            state: Mutex::default(),
            reload: watch::channel(0).0,
            disconnect: tokio::sync::Notify::new(),
            configure: Mutex::new(()),
        })
    }

    pub fn ensure_default_group(&self) -> Result<()> {
        let _guard = self.configure.lock().unwrap();
        if self.server.store.state().device_group.is_some() {
            return Ok(());
        }
        let secret = GroupSecret::generate();
        self.server
            .store
            .save_device_group(Some(DeviceGroupConfig {
                secret_dpapi: protect_bytes_b64(secret.code().as_bytes())?,
                worker: String::new(),
                allow_direct: true,
            }))?;
        self.reload
            .send_modify(|version| *version = version.wrapping_add(1));
        tracing::info!("Auto-initialized personal device group with allow_direct = true");
        Ok(())
    }

    pub fn qr_credentials(&self) -> Option<(String, Option<String>)> {
        let (cfg, secret) = self.settings().ok()?;
        if !cfg.allow_direct {
            return None;
        }
        let worker = (!cfg.worker.trim().is_empty()).then(|| cfg.worker.clone());
        Some((secret.code().to_string(), worker))
    }

    fn settings(&self) -> Result<(DeviceGroupConfig, GroupSecret)> {
        let cfg = self
            .server
            .store
            .state()
            .device_group
            .context("尚未加入设备组")?;
        let decoded = Zeroizing::new(unprotect_bytes_b64(&cfg.secret_dpapi)?);
        let secret = GroupSecret::from_code(std::str::from_utf8(&decoded)?)?;
        Ok((cfg, secret))
    }

    fn local_id(&self) -> String {
        self.server.store.state().host_id
    }

    pub fn api(&self, action: &str, body: &[u8]) -> Result<Value> {
        match action {
            "status" => {
                let format = self.server.store.state().device_group;
                let state = self.state.lock().unwrap();
                let mut devices = state.devices.values().cloned().collect::<Vec<_>>();
                devices.sort_by(|a, b| a.card.name.cmp(&b.card.name));
                Ok(
                    json!({"configured": format.is_some(), "worker": format.as_ref().map_or("", |c| c.worker.as_str()),
                    "allow_direct": format.is_some_and(|c| c.allow_direct), "connected": state.connected, "host_active": state.host_active, "devices": devices}),
                )
            }
            "disconnect" => {
                ensure!(
                    self.state.lock().unwrap().host_active,
                    "当前无设备组远程会话"
                );
                self.disconnect.notify_one();
                Ok(json!({"ok":true}))
            }
            "code" => {
                let (_, secret) = self.settings()?;
                let code = secret.code();
                let qr = qrcode::QrCode::new(code.as_bytes())?
                    .render::<qrcode::render::svg::Color>()
                    .min_dimensions(192, 192)
                    .build();
                Ok(json!({"code": code.as_str(), "qr": qr}))
            }
            "create" | "join" | "configure" | "leave" => {
                let _guard = self.configure.lock().unwrap();
                #[derive(Deserialize, Default)]
                struct Config {
                    #[serde(default)]
                    code: String,
                    #[serde(default)]
                    worker: String,
                    #[serde(default)]
                    allow_direct: bool,
                }
                if action == "leave" {
                    self.server.store.save_device_group(None)?;
                } else {
                    let input: Config = serde_json::from_slice(body)?;
                    let secret = match action {
                        "create" => GroupSecret::generate(),
                        "join" => GroupSecret::from_code(&input.code)?,
                        _ => self.settings()?.1,
                    };
                    let worker = input.worker.trim();
                    GroupHubClient::new(worker, &secret.room_id(), &self.local_id(), Role::Host)?;
                    self.server
                        .store
                        .save_device_group(Some(DeviceGroupConfig {
                            secret_dpapi: protect_bytes_b64(secret.code().as_bytes())?,
                            worker: worker.to_owned(),
                            allow_direct: input.allow_direct,
                        }))?;
                }
                self.reload
                    .send_modify(|version| *version = version.wrapping_add(1));
                Ok(json!({"ok": true}))
            }
            "start" => {
                #[derive(Deserialize)]
                struct Start {
                    device_id: String,
                }
                let peer = serde_json::from_slice::<Start>(body)?.device_id;
                let mut state = self.state.lock().unwrap();
                ensure!(
                    state.connected
                        && state
                            .devices
                            .get(&peer)
                            .is_some_and(|d| d.online && d.card.allow_direct),
                    "对方未开启设备组直连"
                );
                state
                    .viewers
                    .retain(|_, viewer| viewer.touched.elapsed() < Duration::from_secs(60));
                ensure!(state.viewers.len() < 16, "连接数已达上限");
                let session = Uuid::new_v4().simple().to_string();
                state.viewers.insert(
                    session.clone(),
                    Viewer {
                        peer,
                        events: VecDeque::new(),
                        touched: Instant::now(),
                    },
                );
                Ok(json!({"session": session}))
            }
            "events" | "signal" | "proof" | "verify" => {
                #[derive(Deserialize)]
                struct Exchange {
                    session: String,
                    signal: Option<Signal>,
                    challenge: Option<String>,
                    proof: Option<String>,
                }
                let req: Exchange = serde_json::from_slice(body)?;
                let mut state = self.state.lock().unwrap();
                let viewer = state
                    .viewers
                    .get_mut(&req.session)
                    .context("设备组连接已结束")?;
                viewer.touched = Instant::now();
                if action == "events" {
                    return Ok(json!({"events": viewer.events.drain(..).collect::<Vec<_>>() }));
                }
                let peer = viewer.peer.clone();
                let (_, secret) = self.settings()?;
                let local = self.local_id();
                if action == "proof" || action == "verify" {
                    let challenge: [u8; 32] = URL_SAFE_NO_PAD
                        .decode(req.challenge.context("缺少认证挑战")?)?
                        .try_into()
                        .map_err(|_| anyhow!("无效认证挑战"))?;
                    return if action == "proof" {
                        Ok(
                            json!({"proof": URL_SAFE_NO_PAD.encode(secret.proof(&local, &peer, &req.session, &challenge))}),
                        )
                    } else {
                        let proof = URL_SAFE_NO_PAD.decode(req.proof.context("缺少认证证明")?)?;
                        Ok(
                            json!({"valid": secret.verify_proof(&peer, &local, &req.session, &challenge, &proof)}),
                        )
                    };
                }
                let signal = req.signal.context("缺少信令")?;
                let closing = matches!(signal, Signal::Close);
                let command = encrypted_signal(&secret, &local, &peer, &req.session, &signal)?;
                let tx = state.commands.as_ref().context("设备组信令未连接")?;
                tx.try_send(command)?;
                if closing {
                    state.viewers.remove(&req.session);
                }
                Ok(json!({"ok": true}))
            }
            _ => anyhow::bail!("未知设备组操作"),
        }
    }

    pub async fn run(self: Arc<Self>) {
        let mut reload = self.reload.subscribe();
        loop {
            let version = *reload.borrow_and_update();
            if let Ok((cfg, secret)) = self.settings() {
                if let Err(error) = self.run_group(cfg, secret, &mut reload).await {
                    tracing::warn!("Device group synchronization ended: {error:#}");
                }
            }
            *self.state.lock().unwrap() = Runtime::default();
            if *reload.borrow() == version && reload.changed().await.is_err() {
                break;
            }
        }
    }

    fn ice_servers(&self) -> Vec<IceServer> {
        let settings = self.server.store.settings();
        let mut servers = vec![IceServer {
            urls: settings
                .stun_servers
                .into_iter()
                .take(6)
                .map(|server| format!("stun:{server}"))
                .collect(),
            username: None,
            credential: None,
        }];
        if settings.turn_mode == "cloudflare" {
            if let Some(ice) = self.server.turn_mgr.active_ice_credentials() {
                if lumadesk_net::turn::parse_turn_udp_host_port(&ice.turn_url)
                    .is_ok_and(|(host, _)| host.eq_ignore_ascii_case("turn.cloudflare.com"))
                {
                    servers.push(IceServer {
                        urls: vec![
                            "turn:turn.cloudflare.com:3478?transport=udp".into(),
                            "turns:turn.cloudflare.com:443?transport=tcp".into(),
                        ],
                        username: Some(ice.username),
                        credential: Some(ice.credential),
                    });
                }
            }
        }
        servers.retain(|server| !server.urls.is_empty());
        servers
    }

    async fn publish_card(
        &self,
        secret: &GroupSecret,
        cfg: &DeviceGroupConfig,
        tx: &mpsc::Sender<HubCommand>,
    ) -> Result<()> {
        let server = Arc::clone(&self.server);
        let allow_direct = cfg.allow_direct;
        let card = tokio::task::spawn_blocking(move || {
            let st = server.store.state();
            let displays = enumerate_displays().unwrap_or_default();
            let resolution = displays
                .iter()
                .find(|d| d.info.primary)
                .or(displays.first())
                .map_or_else(String::new, |d| {
                    format!("{} × {}", d.info.width, d.info.height)
                });
            DeviceCard {
                name: st.host_name,
                os: "Windows".into(),
                gpu: server.gpu_name.clone(),
                resolution,
                fingerprint: server.store.identity().fingerprint(),
                device_code: Some(st.device_code),
                identity_pub_b64: Some(
                    base64::engine::general_purpose::STANDARD
                        .encode(server.store.identity().public_bytes()),
                ),
                mac: lumadesk_net::discovery::detect_primary_mac_address(),
                allow_direct,
            }
        })
        .await?;
        let ciphertext = secret.seal(
            &EnvelopeContext::Card {
                device: &self.local_id(),
            },
            &card,
        )?;
        tx.send(HubCommand::UpsertCard { ciphertext }).await?;
        Ok(())
    }

    async fn run_group(
        &self,
        cfg: DeviceGroupConfig,
        secret: GroupSecret,
        reload: &mut watch::Receiver<u64>,
    ) -> Result<()> {
        let local = self.local_id();
        let hub = GroupHubClient::new(&cfg.worker, &secret.room_id(), &local, Role::Host)?;
        let (commands, rx) = mpsc::channel(128);
        let (tx, mut events) = mpsc::channel(128);
        let hub_task = tokio::spawn(hub.run(rx, tx));
        self.state.lock().unwrap().commands = Some(commands.clone());
        if let Err(error) = self.publish_card(&secret, &cfg, &commands).await {
            hub_task.abort();
            return Err(error);
        }
        let mut packets = self.server.attach_webrtc_transport();
        let mut active: Option<HostSession> = None;
        let mut next_wake = Instant::now() + Duration::from_millis(5);
        loop {
            let wake_at = tokio::time::Instant::from_std(
                next_wake.min(Instant::now() + Duration::from_millis(5)),
            );
            tokio::select! {
                _ = reload.changed() => {
                    let next = self.settings().ok();
                    let changed_hub = next.is_none_or(|(next_cfg, next_secret)| next_cfg.worker != cfg.worker || next_secret.room_id() != secret.room_id());
                    if changed_hub {
                        let _ = commands.send(HubCommand::RemoveCard).await;
                        let _ = tokio::time::timeout(Duration::from_secs(1), async {
                            while commands.capacity() != commands.max_capacity() {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }).await;
                    }
                    break;
                }
                _ = self.disconnect.notified() => {
                    if let Some(host) = active.take() {
                        let reply = encrypted_signal(&secret, &local, &host.remote, &host.id, &Signal::Close)?;
                        let _ = commands.try_send(reply);
                    }
                    self.state.lock().unwrap().host_active = false;
                }
                event = events.recv() => {
                    let Some(event) = event else { break };
                    match event {
                        HubEvent::Cards { cards } => {
                            let mut state = self.state.lock().unwrap();
                            state.connected = true;
                            state.devices.clear();
                            for card in cards { update_card(&mut state, &secret, &local, card); }
                        }
                        HubEvent::CardUpdated(card) => update_card(&mut self.state.lock().unwrap(), &secret, &local, card),
                        HubEvent::CardRemoved { device_id } => { self.state.lock().unwrap().devices.remove(&device_id); }
                        HubEvent::Presence { device_id, online } => {
                            if let Some(device) = self.state.lock().unwrap().devices.get_mut(&device_id) {
                                device.online = online;
                            }
                        }
                        HubEvent::Disconnected => {
                            let mut state = self.state.lock().unwrap();
                            state.connected = false;
                            for device in state.devices.values_mut() { device.online = false; }
                        }
                        HubEvent::RtcSignal { device_id, target_device_id, session_id, ciphertext } => {
                            if target_device_id != local || device_id == local { continue; }
                            let context = EnvelopeContext::Signal { sender: &device_id, recipient: &local, session: &session_id };
                            let Ok(signal) = secret.open::<Signal>(&context, &ciphertext) else { continue };
                            {
                                let mut state = self.state.lock().unwrap();
                                if let Some(viewer) = state.viewers.get_mut(&session_id).filter(|viewer| viewer.peer == device_id) {
                                    if viewer.events.len() < 128 { viewer.events.push_back(signal); }
                                    continue;
                                }
                            }
                            if !cfg.allow_direct { continue; }
                            if matches!(signal, Signal::Prepare) {
                                let servers = self.ice_servers();
                                let has_turn = servers.iter().any(|s| s.username.is_some());
                                tracing::info!(
                                    "Sending IceServers to {} (session={}, servers={}, has_turn={})",
                                    device_id,
                                    session_id,
                                    servers.len(),
                                    has_turn
                                );
                                let reply = Signal::IceServers { servers };
                                let _ = commands.try_send(encrypted_signal(&secret, &local, &device_id, &session_id, &reply)?);
                                continue;
                            }
                            let same_session = active.as_ref().is_some_and(|host| host.matches(&device_id, &session_id));
                            if same_session && matches!(signal, Signal::Close) {
                                if let Some(host) = active.take() {
                                    tracing::info!("WebRTC session closed by peer ({})", host.diagnostics_summary());
                                }
                                self.state.lock().unwrap().host_active = false;
                            } else if same_session {
                                let host = active.as_mut().unwrap();
                                if let Ok(Some(reply)) = host.signal(signal) {
                                    let _ = commands.try_send(encrypted_signal(&secret, &local, &device_id, &session_id, &reply)?);
                                }
                            } else if let Signal::Offer { sdp } = signal {
                                if let Some(prev) = active.as_ref() {
                                    if should_replace_webrtc_session(prev, &device_id) {
                                        tracing::info!(
                                            "Replacing previous WebRTC session ({}) with new offer from {} ({})",
                                            prev.diagnostics_summary(), device_id, session_id
                                        );
                                        active.take();
                                        self.state.lock().unwrap().host_active = false;
                                    }
                                }
                                let reply = if active.is_some() {
                                    Signal::Reject { message: "宿主已有 WebRTC 会话".into() }
                                } else {
                                    match HostSession::new(&self.server, device_id.clone(), session_id.clone(), &sdp) {
                                        Ok((session, response)) => {
                                            tracing::info!("Accepted WebRTC offer from {} (session={})", device_id, session_id);
                                            active = Some(session);
                                            self.state.lock().unwrap().host_active = true;
                                            response
                                        }
                                        Err(error) => {
                                            tracing::warn!("Failed to start WebRTC session for {}: {error:#}", device_id);
                                            Signal::Reject { message: format!("无法建立 WebRTC 会话：{error}") }
                                        }
                                    }
                                };
                                let _ = commands.try_send(encrypted_signal(&secret, &local, &device_id, &session_id, &reply)?);
                            }
                        }
                    }
                }
                _ = tokio::time::sleep_until(wake_at), if active.is_some() => {
                    let host = active.as_mut().unwrap();
                    match host.tick(&self.server, &secret, &local).await {
                        Ok((candidates, next)) => {
                            next_wake = next;
                            for signal in candidates {
                                let _ = commands.try_send(encrypted_signal(&secret, &local, &host.remote, &host.id, &signal)?);
                            }
                        }
                        Err(error) => {
                            tracing::info!("WebRTC host session ended ({}): {error:#}", host.diagnostics_summary());
                            let signal = Signal::Reject { message: error.to_string() };
                            if let Ok(command) = encrypted_signal(&secret, &local, &host.remote, &host.id, &signal) {
                                let _ = commands.try_send(command);
                            }
                            active.take();
                            self.state.lock().unwrap().host_active = false;
                        }
                    }
                }
                frame = recv_active_capture(&mut active), if active.is_some() => {
                    if let (Some(host), Some(frame)) = (active.as_mut(), frame) {
                        match host.ingest_capture_frame(frame, &self.server, &secret, &local).await {
                            Ok(next) => next_wake = next,
                            Err(error) => {
                                tracing::info!("WebRTC host session ended ({}): {error:#}", host.diagnostics_summary());
                                let signal = Signal::Reject { message: error.to_string() };
                                if let Ok(command) = encrypted_signal(&secret, &local, &host.remote, &host.id, &signal) {
                                    let _ = commands.try_send(command);
                                }
                                active.take();
                                self.state.lock().unwrap().host_active = false;
                            }
                        }
                    }
                }
                packet = packets.recv() => {
                    if let (Some(host), Some(packet)) = (active.as_mut(), packet) {
                        host.receive(packet);
                        for _ in 0..64 {
                            match packets.try_recv() {
                                Ok(pkt) => host.receive(pkt),
                                Err(_) => break,
                            }
                        }
                        match host.poll_outputs(&self.server, &secret, &local).await {
                            Ok(next) => next_wake = next,
                            Err(error) => {
                                tracing::info!("WebRTC host session ended ({}): {error:#}", host.diagnostics_summary());
                                let signal = Signal::Reject { message: error.to_string() };
                                if let Ok(command) = encrypted_signal(&secret, &local, &host.remote, &host.id, &signal) {
                                    let _ = commands.try_send(command);
                                }
                                active.take();
                                self.state.lock().unwrap().host_active = false;
                            }
                        }
                    }
                }
            }
        }
        hub_task.abort();
        Ok(())
    }
}

async fn recv_active_capture(
    active: &mut Option<HostSession>,
) -> Option<crate::group_capture::CaptureFrame> {
    match active.as_mut() {
        Some(host) => host.recv_capture_frame().await,
        None => std::future::pending().await,
    }
}

fn should_replace_webrtc_session(prev: &HostSession, new_remote: &str) -> bool {
    !prev.is_authenticated() || prev.remote == new_remote
}

fn encrypted_signal(
    secret: &GroupSecret,
    sender: &str,
    recipient: &str,
    session: &str,
    signal: &Signal,
) -> Result<HubCommand> {
    let context = EnvelopeContext::Signal {
        sender,
        recipient,
        session,
    };
    Ok(HubCommand::RtcSignal {
        target_device_id: recipient.into(),
        session_id: session.into(),
        ciphertext: secret.seal(&context, signal)?,
    })
}

fn update_card(state: &mut Runtime, secret: &GroupSecret, local: &str, record: CardRecord) {
    if record.device_id == local {
        return;
    }
    let context = EnvelopeContext::Card {
        device: &record.device_id,
    };
    if let Ok(card) = secret.open(&context, &record.ciphertext) {
        state.devices.insert(
            record.device_id.clone(),
            Device {
                device_id: record.device_id,
                online: record.online,
                card,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumadesk_net::state::HostStateStore;

    #[test]
    fn group_settings_are_dpapi_protected_and_restore_after_restart() {
        let directory = std::env::temp_dir().join(format!("strata-group-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let store = HostStateStore::load_or_create(path.clone());
        let group = DeviceGroup::new(Arc::new(HostServer::new(store)));
        assert_eq!(group.api("status", b"").unwrap()["configured"], false);
        assert!(group.api("code", b"").is_err());
        assert!(group.api("join", br#"{"code":"invalid"}"#).is_err());
        assert!(group
            .api("create", br#"{"worker":"http://example.org"}"#)
            .is_err());
        assert_eq!(group.api("status", b"").unwrap()["configured"], false);
        group
            .api(
                "create",
                br#"{"worker":"https://example.org","allow_direct":true}"#,
            )
            .unwrap();
        let code = group.api("code", b"").unwrap();
        assert!(code["qr"].as_str().unwrap().contains("<svg"));
        let file = std::fs::read(&path).unwrap();
        assert!(!file.starts_with(&[0xef, 0xbb, 0xbf]));
        assert!(!std::str::from_utf8(&file)
            .unwrap()
            .contains(code["code"].as_str().unwrap()));

        let restored = DeviceGroup::new(Arc::new(HostServer::new(HostStateStore::load_or_create(
            path.clone(),
        ))));
        assert_eq!(restored.api("code", b"").unwrap()["code"], code["code"]);
        assert_eq!(restored.api("status", b"").unwrap()["allow_direct"], true);
        assert!(restored
            .api("start", br#"{"device_id":"unverified"}"#)
            .is_err());
        restored.api("leave", b"{}").unwrap();
        assert!(restored.api("code", b"").is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn card_and_signal_envelopes_reject_relabeling() {
        let secret = GroupSecret::generate();
        let mut state = Runtime::default();
        let ciphertext = secret
            .seal(
                &EnvelopeContext::Card { device: "a" },
                &DeviceCard {
                    name: "Device".into(),
                    os: "Windows".into(),
                    gpu: String::new(),
                    resolution: String::new(),
                    fingerprint: String::new(),
                    device_code: None,
                    identity_pub_b64: None,
                    mac: None,
                    allow_direct: true,
                },
            )
            .unwrap();
        update_card(
            &mut state,
            &secret,
            "local",
            CardRecord {
                device_id: "b".into(),
                ciphertext: ciphertext.clone(),
                updated_at: 1,
                online: true,
            },
        );
        assert!(state.devices.is_empty());
        update_card(
            &mut state,
            &secret,
            "local",
            CardRecord {
                device_id: "a".into(),
                ciphertext,
                updated_at: 1,
                online: true,
            },
        );
        assert!(state.devices["a"].online);
        let HubCommand::RtcSignal { ciphertext, .. } =
            encrypted_signal(&secret, "a", "local", "good", &Signal::Prepare).unwrap()
        else {
            panic!("unexpected command")
        };
        let wrong = EnvelopeContext::Signal {
            sender: "a",
            recipient: "local",
            session: "different",
        };
        assert!(secret.open::<Signal>(&wrong, &ciphertext).is_err());
    }

    #[test]
    fn same_device_or_unauthenticated_webrtc_offer_replaces_active_session() {
        let directory = std::env::temp_dir().join(format!("strata-offer-replace-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let store = HostStateStore::load_or_create(&path);
        let server = Arc::new(HostServer::new(store));

        let mut peer_a = strata_core::rtc::Peer::new(Instant::now(), false);
        let offer_a = peer_a.offer(strata_core::rtc::Direction::RecvOnly).unwrap();
        let (mut host, answer) =
            HostSession::new(&server, "device-a".into(), "sess-1".into(), &offer_a).unwrap();
        assert!(matches!(answer, Signal::Answer { .. }));
        assert!(!host.is_authenticated());
        // Unauthenticated session is replaced even when a different device sends an offer.
        assert!(should_replace_webrtc_session(&host, "device-b"));

        // Once authenticated for device-a, only device-a may replace it; device-b must be rejected.
        host.mark_authenticated_for_test();
        assert!(should_replace_webrtc_session(&host, "device-a"));
        assert!(!should_replace_webrtc_session(&host, "device-b"));

        let mut peer_a2 = strata_core::rtc::Peer::new(Instant::now(), false);
        let offer_a2 = peer_a2.offer(strata_core::rtc::Direction::RecvOnly).unwrap();
        let (replacement, answer2) =
            HostSession::new(&server, "device-a".into(), "sess-2".into(), &offer_a2).unwrap();
        assert!(matches!(answer2, Signal::Answer { .. }));
        assert_eq!(replacement.id, "sess-2");

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn host_first_start_auto_initializes_device_group() {
        let directory = std::env::temp_dir().join(format!("strata-group-auto-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let group = DeviceGroup::new(Arc::new(HostServer::new(HostStateStore::load_or_create(
            &path,
        ))));
        assert_eq!(group.api("status", b"").unwrap()["configured"], false);

        group.ensure_default_group().unwrap();
        let status = group.api("status", b"").unwrap();
        assert_eq!(status["configured"], true);
        assert_eq!(status["allow_direct"], true);
        let code = group.api("code", b"").unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(strata_core::group::GroupSecret::from_code(&code).is_ok());
        assert_eq!(group.qr_credentials(), Some((code.clone(), None)));

        // Calling ensure_default_group again must be idempotent and never clobber existing group.
        group.ensure_default_group().unwrap();
        assert_eq!(group.api("code", b"").unwrap()["code"], code);

        // Verify host_config.json stays BOM-free and never leaks the group sync code in plaintext.
        let file = std::fs::read(&path).unwrap();
        assert!(!file.starts_with(&[0xef, 0xbb, 0xbf]));
        assert!(!std::str::from_utf8(&file).unwrap().contains(&code));

        // Turning off allow_direct stops embedding group_code in QR and survives ensure_default_group.
        group
            .api("configure", br#"{"worker":"","allow_direct":false}"#)
            .unwrap();
        group.ensure_default_group().unwrap();
        assert_eq!(group.api("status", b"").unwrap()["allow_direct"], false);
        assert!(group.qr_credentials().is_none());

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
