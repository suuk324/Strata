use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use lumadesk_capture::enumerate_displays;
use lumadesk_net::dpapi::{protect_bytes_b64, unprotect_bytes_b64};
use lumadesk_net::server::HostServer;
use lumadesk_net::state::DeviceGroupConfig;
use lumadesk_proto::signaling::sanitize_worker_url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{CardRecord, GroupHubClient, HubCommand, HubEvent, Role};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use zeroize::Zeroizing;

mod v5;
use strata_core::v5::{session::V5Telemetry, signal::V5Signal};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveV5Summary {
    pub peer_id: String,
    pub peer_name: String,
    pub route: String,
    pub mode: String,
    pub is_relay: bool,
    pub fps: f32,
    pub bitrate_mbps: f32,
    pub rtt_ms: f32,
    pub loss_pct: f32,
    pub jitter_ms: f32,
}

pub(super) struct ActiveSessionControl {
    #[allow(dead_code)]
    session_id: [u8; 16],
    preempt_tx: Option<tokio::sync::oneshot::Sender<String>>,
    host_disconnect_tx: Option<tokio::sync::oneshot::Sender<()>>,
    abort_tx: tokio::sync::watch::Sender<bool>,
    capture_cmd: Option<tokio::sync::mpsc::Sender<crate::group_capture::CaptureCommand>>,
    mode_label: String,
    on_preempt: Option<Box<dyn FnOnce(&str) + Send>>,
}

struct Runtime {
    connected: bool,
    hub_state: String,
    hub_error: Option<String>,
    host_active: bool,
    active_peer: Option<String>,
    active_peer_name: Option<String>,
    active_mode: Option<String>,
    active_session_id: Option<[u8; 16]>,
    active_control: Option<ActiveSessionControl>,
    session_epoch: u64,
    commands: Option<mpsc::Sender<HubCommand>>,
    devices: HashMap<String, Device>,
    viewers: HashMap<String, Viewer>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            connected: false,
            hub_state: "connecting".to_string(),
            hub_error: None,
            host_active: false,
            active_peer: None,
            active_peer_name: None,
            active_mode: None,
            active_session_id: None,
            active_control: None,
            session_epoch: 0,
            commands: None,
            devices: HashMap::new(),
            viewers: HashMap::new(),
        }
    }
}

pub(super) struct SessionClaim {
    group: Arc<DeviceGroup>,
    session_id: [u8; 16],
}

impl SessionClaim {
    pub(super) fn attach_host_session(
        &self,
        host: &mut crate::group_session::HostSession,
        mode_label: &str,
    ) {
        let (disc_tx, disc_rx) = tokio::sync::oneshot::channel();
        host.attach_host_disconnect(disc_rx);
        let cap_cmd = host.capture_command_sender();
        let mut state = self.group.state.lock().unwrap();
        if state.active_session_id == Some(self.session_id) {
            state.active_mode = Some(mode_label.to_string());
            if let Some(ctrl) = state.active_control.as_mut() {
                ctrl.host_disconnect_tx = Some(disc_tx);
                ctrl.capture_cmd = cap_cmd;
                ctrl.mode_label = mode_label.to_string();
            }
        }
    }
}

impl Drop for SessionClaim {
    fn drop(&mut self) {
        self.group.server.set_v5_lan_peer(None);
        self.group.telemetry.send_replace(None);
        let mut state = self.group.state.lock().unwrap();
        if state.active_session_id == Some(self.session_id) {
            state.host_active = false;
            state.active_peer = None;
            state.active_peer_name = None;
            state.active_mode = None;
            state.active_session_id = None;
            state.active_control = None;
            state.session_epoch = state.session_epoch.wrapping_add(1);
        }
        drop(state);
        self.group.session_ended.notify_waiters();
    }
}

pub struct DeviceGroup {
    server: Arc<HostServer>,
    state: Mutex<Runtime>,
    reload: watch::Sender<u64>,
    disconnect: tokio::sync::Notify,
    session_ended: tokio::sync::Notify,
    preempt_lock: tokio::sync::Mutex<()>,
    configure: Mutex<()>,
    telemetry: watch::Sender<Option<V5Telemetry>>,
    topology: Arc<Mutex<Option<Value>>>,
    pin_gate: Arc<Mutex<v5::PinGate>>,
    fixed_pin_gate: Arc<Mutex<v5::FixedPinGate>>,
    #[cfg(test)]
    test_hooks: Mutex<v5::AssistTestHooks>,
}

impl DeviceGroup {
    pub fn new(server: Arc<HostServer>) -> Arc<Self> {
        Arc::new(Self {
            server,
            state: Mutex::default(),
            reload: watch::channel(0).0,
            disconnect: tokio::sync::Notify::new(),
            session_ended: tokio::sync::Notify::new(),
            preempt_lock: tokio::sync::Mutex::new(()),
            configure: Mutex::new(()),
            telemetry: watch::channel(None).0,
            topology: Arc::new(Mutex::new(None)),
            pin_gate: Arc::new(Mutex::new(v5::PinGate::default())),
            fixed_pin_gate: Arc::new(Mutex::new(v5::FixedPinGate::default())),
            #[cfg(test)]
            test_hooks: Mutex::default(),
        })
    }

    pub(super) fn device_display_name(&self, device_id: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .devices
            .get(device_id)
            .map(|d| d.card.name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "其他空间设备".to_string())
    }

    pub fn has_active_session(&self) -> bool {
        self.server.store.telemetry().connected || self.state.lock().unwrap().host_active
    }

    pub fn live_v5_summary(&self) -> Option<LiveV5Summary> {
        let state = self.state.lock().unwrap();
        if !state.host_active {
            return None;
        }
        let peer_id = state.active_peer.clone().unwrap_or_default();
        let peer_name = state
            .active_peer_name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| {
                state
                    .devices
                    .get(&peer_id)
                    .map(|d| d.card.name.trim().to_string())
                    .filter(|n| !n.is_empty())
            })
            .unwrap_or_else(|| "远程设备".to_string());
        let mode = state
            .active_mode
            .clone()
            .or_else(|| {
                state
                    .active_control
                    .as_ref()
                    .map(|c| c.mode_label.clone())
                    .filter(|m| !m.is_empty())
            })
            .unwrap_or_else(|| "远程桌面".to_string());
        drop(state);

        let telem = self.telemetry.borrow().clone();
        let (route, is_relay, fps, bitrate_mbps, rtt_ms, loss_pct, jitter_ms) = match telem {
            Some(t) => {
                let is_relay = t.route == strata_core::v5::session::Route::Relay;
                let r = match t.route {
                    strata_core::v5::session::Route::Lan => "LAN 直连".to_string(),
                    strata_core::v5::session::Route::Wan => "P2P 直连".to_string(),
                    strata_core::v5::session::Route::Relay => "TURN 中继".to_string(),
                };
                (
                    r,
                    is_relay,
                    t.fps as f32,
                    (t.bitrate_kbps as f32) / 1000.0,
                    t.rtt_ms.unwrap_or(0.0) as f32,
                    t.loss_pct.unwrap_or(0.0) as f32,
                    t.jitter_ms.unwrap_or(0.0) as f32,
                )
            }
            None => ("正在连接".to_string(), false, 0.0, 0.0, 0.0, 0.0, 0.0),
        };
        Some(LiveV5Summary {
            peer_id,
            peer_name,
            route,
            mode,
            is_relay,
            fps,
            bitrate_mbps,
            rtt_ms,
            loss_pct,
            jitter_ms,
        })
    }

    pub fn apply_host_privacy(&self, mode: &str) {
        let cmd_tx = self
            .state
            .lock()
            .unwrap()
            .active_control
            .as_ref()
            .and_then(|c| c.capture_cmd.clone());
        if let Some(tx) = cmd_tx {
            let _ = tx.try_send(crate::group_capture::CaptureCommand::HostApplyPrivacy(
                mode.to_string(),
            ));
        }
    }

    pub fn apply_host_mute(&self, mute: bool) {
        let cmd_tx = self
            .state
            .lock()
            .unwrap()
            .active_control
            .as_ref()
            .and_then(|c| c.capture_cmd.clone());
        if let Some(tx) = cmd_tx {
            let _ = tx.try_send(crate::group_capture::CaptureCommand::HostApplyHostMute(
                mute,
            ));
        }
    }

    pub fn disconnect_active_and_confirm(
        &self,
        timeout: Duration,
    ) -> std::result::Result<(), lumadesk_net::DisconnectError> {
        let mut v5_triggered = false;
        {
            let mut state = self.state.lock().unwrap();
            if state.host_active || state.active_control.is_some() {
                v5_triggered = true;
                if let Some(ctrl) = state.active_control.as_mut() {
                    if let Some(ref cmd_tx) = ctrl.capture_cmd {
                        let _ = cmd_tx.try_send(crate::group_capture::CaptureCommand::Release);
                    }
                    if let Some(disc_tx) = ctrl.host_disconnect_tx.take() {
                        let _ = disc_tx.send(());
                    }
                }
            }
        }
        if v5_triggered {
            self.disconnect.notify_waiters();
            let deadline = Instant::now() + timeout;
            let graceful_until = Instant::now() + timeout.min(Duration::from_millis(650));
            let mut aborted = false;
            loop {
                {
                    let state = self.state.lock().unwrap();
                    if !state.host_active {
                        break;
                    }
                    if !aborted && Instant::now() >= graceful_until {
                        aborted = true;
                        if let Some(ctrl) = state.active_control.as_ref() {
                            let _ = ctrl.abort_tx.send(true);
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(lumadesk_net::DisconnectError::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        if self.server.store.telemetry().connected {
            self.server.disconnect_and_confirm(timeout)?;
        }
        Ok(())
    }

    pub(super) fn is_session_busy(&self) -> bool {
        if self.server.store.telemetry().connected {
            return true;
        }
        let state = self.state.lock().unwrap();
        state.host_active || state.active_control.is_some()
    }

    pub(super) fn try_claim_session_if_idle(
        self: &Arc<Self>,
        session_id: [u8; 16],
        peer_id: String,
        on_preempt: Option<Box<dyn FnOnce(&str) + Send>>,
    ) -> Option<(
        SessionClaim,
        tokio::sync::oneshot::Receiver<String>,
        tokio::sync::watch::Receiver<bool>,
    )> {
        if self.server.store.telemetry().connected {
            return None;
        }
        let mut state = self.state.lock().unwrap();
        if state.host_active || state.active_control.is_some() {
            return None;
        }
        let (preempt_tx, preempt_rx) = tokio::sync::oneshot::channel();
        let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
        let peer_name = state
            .devices
            .get(&peer_id)
            .map(|d| d.card.name.trim().to_string())
            .filter(|name| !name.is_empty());
        state.host_active = true;
        state.active_peer = Some(peer_id);
        state.active_peer_name = peer_name;
        state.active_mode = None;
        state.active_session_id = Some(session_id);
        state.session_epoch = state.session_epoch.wrapping_add(1);
        state.active_control = Some(ActiveSessionControl {
            session_id,
            preempt_tx: Some(preempt_tx),
            host_disconnect_tx: None,
            abort_tx,
            capture_cmd: None,
            mode_label: String::new(),
            on_preempt,
        });
        Some((
            SessionClaim {
                group: self.clone(),
                session_id,
            },
            preempt_rx,
            abort_rx,
        ))
    }

    pub(super) async fn claim_session_with_preempt(
        self: &Arc<Self>,
        session_id: [u8; 16],
        peer_id: String,
        peer_display_name: &str,
        on_preempt: Option<Box<dyn FnOnce(&str) + Send>>,
    ) -> Result<(
        SessionClaim,
        tokio::sync::oneshot::Receiver<String>,
        tokio::sync::watch::Receiver<bool>,
    )> {
        let _guard = self.preempt_lock.lock().await;
        let existing = {
            let mut state = self.state.lock().unwrap();
            let ctrl = state.active_control.take();
            let active = state.host_active || state.active_peer.is_some() || ctrl.is_some();
            (active, ctrl, state.active_session_id)
        };
        if existing.0 {
            if let Some(mut ctrl) = existing.1 {
                if let Some(cb) = ctrl.on_preempt.take() {
                    cb(peer_display_name);
                }
                if let Some(tx) = ctrl.preempt_tx.take() {
                    let _ = tx.send(peer_display_name.to_string());
                }
                let abort_tx = ctrl.abort_tx;
                let released = tokio::time::timeout(Duration::from_millis(550), async {
                    loop {
                        let notified = self.session_ended.notified();
                        {
                            let st = self.state.lock().unwrap();
                            if !st.host_active && st.active_session_id != existing.2 {
                                return;
                            }
                        }
                        notified.await;
                    }
                })
                .await
                .is_ok();
                if !released {
                    let _ = abort_tx.send(true);
                    let _ = tokio::time::timeout(Duration::from_millis(350), async {
                        loop {
                            let notified = self.session_ended.notified();
                            {
                                let st = self.state.lock().unwrap();
                                if !st.host_active && st.active_session_id != existing.2 {
                                    return;
                                }
                            }
                            notified.await;
                        }
                    })
                    .await;
                }
            }
            let mut state = self.state.lock().unwrap();
            state.host_active = false;
            state.active_peer = None;
            state.active_peer_name = None;
            state.active_mode = None;
            state.active_session_id = None;
            state.active_control = None;
            state.session_epoch = state.session_epoch.wrapping_add(1);
        }
        ensure!(
            !self.server.store.telemetry().connected,
            "电脑正被其他设备远程控制中"
        );
        let (preempt_tx, preempt_rx) = tokio::sync::oneshot::channel();
        let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
        let mut state = self.state.lock().unwrap();
        state.host_active = true;
        state.active_peer = Some(peer_id);
        state.active_peer_name = Some(peer_display_name.to_string());
        state.active_mode = None;
        state.active_session_id = Some(session_id);
        state.session_epoch = state.session_epoch.wrapping_add(1);
        state.active_control = Some(ActiveSessionControl {
            session_id,
            preempt_tx: Some(preempt_tx),
            host_disconnect_tx: None,
            abort_tx,
            capture_cmd: None,
            mode_label: String::new(),
            on_preempt,
        });
        Ok((
            SessionClaim {
                group: self.clone(),
                session_id,
            },
            preempt_rx,
            abort_rx,
        ))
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
                member_keys: Default::default(),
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
        let cleaned = sanitize_worker_url(&cfg.worker);
        let worker = (!cleaned.is_empty()).then_some(cleaned);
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

    pub fn group_peer_connect_info(
        &self,
        device_id: &str,
    ) -> Result<(String, String, String, String, String, [u8; 32])> {
        let (cfg, secret) = self.settings()?;
        let local_id = self.local_id();
        let state = self.state.lock().unwrap();
        let dev = state
            .devices
            .get(device_id)
            .context("未在当前设备空间找到目标设备")?;
        anyhow::ensure!(
            dev.card.allow_direct,
            "该设备（{}）当前仅支持作为控制端，暂不支持被桌面远程接管",
            dev.card.os
        );
        let key_b64 = dev
            .card
            .identity_pub_b64
            .as_deref()
            .or_else(|| cfg.member_keys.get(device_id).map(|s| s.as_str()))
            .context("目标设备缺少身份公钥，请先等待设备上线刷新名片")?;
        let pubkey = v5::decode_key(key_b64).context("目标设备公钥无效")?;
        Ok((
            secret.code().to_string(),
            sanitize_worker_url(&cfg.worker),
            local_id,
            device_id.to_string(),
            dev.card.name.clone(),
            pubkey,
        ))
    }

    pub fn group_secret_and_worker(&self) -> Option<(String, String)> {
        let (cfg, secret) = self.settings().ok()?;
        Some((secret.code().to_string(), cfg.worker))
    }

    pub fn api(&self, action: &str, body: &[u8]) -> Result<Value> {
        match action {
            "status" => {
                let format = self.server.store.state().device_group;
                let lan_up = !lumadesk_net::discovery::collect_host_ip_inventory()
                    .lan_ipv4s
                    .is_empty();
                let state = self.state.lock().unwrap();
                let mut devices = state
                    .devices
                    .values()
                    .map(|d| {
                        let wol_eligible = !d.online
                            && d.card.allow_direct
                            && d.card.os.eq_ignore_ascii_case("Windows")
                            && d.card
                                .mac
                                .as_deref()
                                .is_some_and(|m| lumadesk_net::wol::parse_mac(m).is_ok())
                            && lan_up;
                        json!({
                            "device_id": d.device_id,
                            "online": d.online,
                            "allow_direct": d.card.allow_direct,
                            "wol_eligible": wol_eligible,
                            "card": {
                                "name": d.card.name,
                                "os": d.card.os,
                                "gpu": d.card.gpu,
                                "resolution": d.card.resolution,
                                "device_code": d.card.device_code,
                                "identity_pub_b64": d.card.identity_pub_b64,
                                "mac": d.card.mac,
                                "allow_direct": d.card.allow_direct,
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                devices.sort_by(|a, b| {
                    a["card"]["name"]
                        .as_str()
                        .cmp(&b["card"]["name"].as_str())
                });
                let hub_state = if format.is_some() {
                    state.hub_state.as_str()
                } else {
                    "disconnected"
                };
                let hub_error = if format.is_some() {
                    state.hub_error.as_deref()
                } else {
                    None
                };
                Ok(json!({
                    "configured": format.is_some(),
                    "worker": format.as_ref().map_or("", |c| c.worker.as_str()),
                    "allow_direct": format.is_some_and(|c| c.allow_direct),
                    "connected": state.connected,
                    "hub_state": hub_state,
                    "hub_error": hub_error,
                    "host_active": state.host_active,
                    "devices": devices
                }))
            }
            "disconnect" => {
                ensure!(
                    self.state.lock().unwrap().host_active,
                    "当前无设备组远程会话"
                );
                self.disconnect.notify_waiters();
                Ok(json!({"ok":true}))
            }
            "code" | "export" => {
                let (cfg, secret) = self.settings()?;
                let code = secret.code();
                let qr = qrcode::QrCode::new(code.as_bytes())?
                    .render::<qrcode::render::svg::Color>()
                    .min_dimensions(192, 192)
                    .build();
                let member_count = self.state.lock().unwrap().devices.len();
                Ok(json!({
                    "code": code.as_str(),
                    "qr": qr,
                    "worker": cfg.worker,
                    "allow_direct": cfg.allow_direct,
                    "member_count": member_count
                }))
            }
            "reset" | "create" | "join" | "configure" | "leave" => {
                let _guard = self.configure.lock().unwrap();
                #[derive(Deserialize, Default)]
                struct Config {
                    #[serde(default)]
                    code: String,
                    #[serde(default)]
                    worker: String,
                    #[serde(default)]
                    allow_direct: bool,
                    #[serde(default)]
                    mode: Option<String>, // "switch" | "merge"
                }
                if action == "leave" {
                    if let Some(tx) = self.state.lock().unwrap().commands.as_ref() {
                        let _ = tx.try_send(HubCommand::RemoveCard);
                    }
                    self.server.store.save_device_group(None)?;
                    {
                        let mut st = self.state.lock().unwrap();
                        st.connected = false;
                        st.hub_state = "disconnected".into();
                        st.hub_error = None;
                    }
                    self.reload
                        .send_modify(|version| *version = version.wrapping_add(1));
                    return Ok(json!({"ok": true}));
                }

                let input: Config = serde_json::from_slice(body).unwrap_or_default();
                let (parsed_code, parsed_worker) =
                    parse_join_input(&input.code, &input.worker);
                let existing = self.settings().ok();

                if action == "join"
                    && existing.is_some()
                    && !matches!(input.mode.as_deref(), Some("switch" | "merge"))
                {
                    let (old_cfg, old_secret) = existing.as_ref().unwrap();
                    let new_secret = GroupSecret::from_code(&parsed_code)?;
                    if new_secret.room_id() != old_secret.room_id() {
                        return Ok(json!({
                            "ok": false,
                            "confirm_required": true,
                            "existing_count": self.state.lock().unwrap().devices.len(),
                            "existing_worker": sanitize_worker_url(&old_cfg.worker),
                        }));
                    }
                }

                let secret = match action {
                    "create" | "reset" => GroupSecret::generate(),
                    "join" => GroupSecret::from_code(&parsed_code)?,
                    _ => self.settings()?.1,
                };
                let worker = if let Some(explicit_or_json_worker) = parsed_worker {
                    explicit_or_json_worker
                } else if matches!(action, "reset" | "join") {
                    existing
                        .as_ref()
                        .map(|(old, _)| sanitize_worker_url(&old.worker))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let allow_direct = if matches!(action, "reset" | "join") && body.is_empty() {
                    existing.as_ref().is_none_or(|(old, _)| old.allow_direct)
                } else if action == "reset" {
                    existing.as_ref().is_none_or(|(old, _)| old.allow_direct)
                } else {
                    input.allow_direct
                };

                if let Some((_, ref old_secret)) = existing {
                    if old_secret.room_id() != secret.room_id() {
                        if let Some(tx) = self.state.lock().unwrap().commands.as_ref() {
                            let _ = tx.try_send(HubCommand::RemoveCard);
                        }
                    }
                }

                GroupHubClient::new(&worker, &secret.room_id(), &self.local_id(), Role::Host)?;
                let merge_mode = action == "join" && input.mode.as_deref() == Some("merge");
                let member_keys = match existing.as_ref() {
                    Some((old, old_secret))
                        if old_secret.room_id() == secret.room_id() || merge_mode =>
                    {
                        old.member_keys.clone()
                    }
                    _ => Default::default(),
                };
                let previous_code = if merge_mode {
                    existing.as_ref().map(|(_, s)| s.code().to_string())
                } else {
                    None
                };

                self.server
                    .store
                    .save_device_group(Some(DeviceGroupConfig {
                        secret_dpapi: protect_bytes_b64(secret.code().as_bytes())?,
                        worker: worker.clone(),
                        allow_direct,
                        member_keys,
                    }))?;
                {
                    let mut st = self.state.lock().unwrap();
                    st.connected = false;
                    st.hub_state = "connecting".into();
                    st.hub_error = None;
                }
                self.reload
                    .send_modify(|version| *version = version.wrapping_add(1));

                let code_str = secret.code();
                let qr = qrcode::QrCode::new(code_str.as_bytes())?
                    .render::<qrcode::render::svg::Color>()
                    .min_dimensions(192, 192)
                    .build();
                Ok(json!({
                    "ok": true,
                    "code": code_str.as_str(),
                    "worker": worker,
                    "qr": qr,
                    "merged": merge_mode,
                    "previous_code": previous_code,
                }))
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

    pub fn v5_send_wol(&self, body: &[u8]) -> Result<Value> {
        #[derive(Deserialize)]
        struct WolReq {
            device_id: String,
            #[serde(default)]
            mac: Option<String>,
        }
        let req: WolReq = serde_json::from_slice(body)?;
        let state = self.state.lock().unwrap();
        let dev = state
            .devices
            .get(&req.device_id)
            .context("目标设备不在设备空间内")?;
        ensure!(!dev.online, "设备当前已在线，无需唤醒");
        ensure!(
            dev.card.os.eq_ignore_ascii_case("Windows"),
            "仅支持向 Windows 有线设备发送远程唤醒"
        );
        let mac = req
            .mac
            .as_deref()
            .or(dev.card.mac.as_deref())
            .filter(|m| !m.trim().is_empty())
            .context("目标设备缺少有效有线网卡 MAC 地址")?;
        let name = dev.card.name.clone();
        let mac_owned = mac.to_string();
        drop(state);

        lumadesk_net::wol::send_wol_packet(&mac_owned)?;
        Ok(json!({
            "ok": true,
            "message": format!("已向 {name} ({mac_owned}) 发送局域网唤醒包（需电脑插网线通电且已在 BIOS 与网卡启用 Wake-on-LAN）")
        }))
    }

    pub async fn run(self: Arc<Self>) {
        let mut reload = self.reload.subscribe();
        loop {
            let version = *reload.borrow_and_update();
            let mut had_error = false;
            let configured = match self.settings() {
                Ok((cfg, secret)) => {
                    if let Err(error) = self.run_group(cfg, secret, &mut reload).await {
                        tracing::warn!("Device group synchronization ended: {error:#}");
                        had_error = true;
                    }
                    true
                }
                Err(_) => false,
            };
            {
                let mut state = self.state.lock().unwrap();
                state.connected = false;
                if !configured {
                    state.hub_state = "disconnected".into();
                    state.hub_error = None;
                } else if !had_error {
                    state.hub_state = "connecting".into();
                    state.hub_error = None;
                }
                state.commands = None;
                state.devices.clear();
                state.viewers.clear();
            }
            if *reload.borrow() == version && reload.changed().await.is_err() {
                break;
            }
        }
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
        self: &Arc<Self>,
        cfg: DeviceGroupConfig,
        secret: GroupSecret,
        reload: &mut watch::Receiver<u64>,
    ) -> Result<()> {
        let local = self.local_id();
        {
            let mut state = self.state.lock().unwrap();
            state.connected = false;
            state.hub_state = "connecting".into();
            state.hub_error = None;
        }
        let hub = match GroupHubClient::new(&cfg.worker, &secret.room_id(), &local, Role::Host) {
            Ok(hub) => hub,
            Err(error) => {
                let mut state = self.state.lock().unwrap();
                state.connected = false;
                state.hub_state = "error".into();
                state.hub_error = Some(format!("Worker 地址格式无效：{error}"));
                return Err(error);
            }
        };
        let (commands, rx) = mpsc::channel(128);
        let (tx, mut events) = mpsc::channel(128);
        let hub_task = tokio::spawn(hub.run(rx, tx));
        self.state.lock().unwrap().commands = Some(commands.clone());
        if let Err(error) = self.publish_card(&secret, &cfg, &commands).await {
            hub_task.abort();
            return Err(error);
        }
        let mut tasks = tokio::task::JoinSet::new();
        let mut active: Option<v5::Active> = None;
        loop {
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
                    if let Some(host) = active.as_ref() {
                        tasks.abort_all();
                        self.telemetry.send_replace(None);
                        let close = V5Signal::SessionClose(strata_core::v5::signal::SessionClose {
                            session_id: host.session_id, reason: "host_disconnect".into(),
                        });
                        if let Ok(reply) = encrypted_signal(&secret, &local, &host.peer, &host.id, &close) {
                            let _ = commands.try_send(reply);
                        }
                    }
                }
                event = events.recv() => {
                    let Some(event) = event else { break };
                    match event {
                        HubEvent::Connected => {
                            let mut state = self.state.lock().unwrap();
                            state.connected = true;
                            state.hub_state = "connected".into();
                            state.hub_error = None;
                        }
                        HubEvent::ConnectError { detail } => {
                            tracing::warn!("Device group hub connect error: {detail}");
                            let mut state = self.state.lock().unwrap();
                            state.connected = false;
                            state.hub_state = "error".into();
                            state.hub_error = Some(detail);
                            for device in state.devices.values_mut() {
                                device.online = false;
                            }
                        }
                        HubEvent::Cards { cards } => {
                            let mut state = self.state.lock().unwrap();
                            state.connected = true;
                            state.hub_state = "connected".into();
                            state.hub_error = None;
                            state.devices.clear();
                            for card in cards { update_card(&mut state, &secret, &local, card); }
                            let identities: Vec<_> = state.devices.values().filter_map(|device| {
                                let key = device.card.identity_pub_b64.as_ref()?;
                                v5::decode_key(key)?;
                                Some((device.device_id.clone(), key.clone()))
                            }).collect();
                            drop(state);
                            for (id, key) in identities {
                                let _ = self.server.store.update_group_member_key(&cfg.secret_dpapi, &id, Some(&key));
                            }
                        }
                        HubEvent::CardUpdated(card) => {
                            let id = card.device_id.clone();
                            let key = {
                                let mut state = self.state.lock().unwrap();
                                update_card(&mut state, &secret, &local, card);
                                state.devices.get(&id).and_then(|device| device.card.identity_pub_b64.clone())
                            };
                            if let Some(key) = key.filter(|key| v5::decode_key(key).is_some()) {
                                let _ = self.server.store.update_group_member_key(&cfg.secret_dpapi, &id, Some(&key));
                            }
                        },
                        HubEvent::CardRemoved { device_id } => {
                            let _ = self.server.store.update_group_member_key(&cfg.secret_dpapi, &device_id, None);
                            self.state.lock().unwrap().devices.remove(&device_id);
                            if active.as_ref().is_some_and(|host| host.peer == device_id) {
                                tasks.abort_all();
                            }
                        }
                        HubEvent::Presence { device_id, online } => {
                            if let Some(device) = self.state.lock().unwrap().devices.get_mut(&device_id) {
                                device.online = online;
                            }
                        }
                        HubEvent::Disconnected => {
                            let mut state = self.state.lock().unwrap();
                            state.connected = false;
                            state.hub_state = "disconnected".into();
                            state.hub_error = Some("信令连接已断开，正在重连".into());
                            for device in state.devices.values_mut() { device.online = false; }
                        }
                        HubEvent::RtcSignal { device_id, target_device_id, session_id, ciphertext } => {
                            if target_device_id != local || device_id == local { continue; }
                            let context = EnvelopeContext::Signal { sender: &device_id, recipient: &local, session: &session_id };
                            {
                                let mut state = self.state.lock().unwrap();
                                if let Some(viewer) = state.viewers.get_mut(&session_id).filter(|viewer| viewer.peer == device_id) {
                                    if viewer.events.len() < 128 {
                                        if let Ok(signal) = secret.open::<Signal>(&context, &ciphertext) {
                                            viewer.events.push_back(signal);
                                        }
                                    }
                                    continue;
                                }
                            }
                            if !cfg.allow_direct { continue; }
                            let Ok(signal) = secret.open::<V5Signal>(&context, &ciphertext) else {
                                if matches!(secret.open::<Signal>(&context, &ciphertext), Ok(Signal::Prepare | Signal::Offer { .. })) {
                                    let reject = Signal::Reject { message: "此设备空间宿主需要 v5 控制端".into() };
                                    if let Ok(message) = encrypted_signal(&secret, &local, &device_id, &session_id, &reject) {
                                        let _ = commands.try_send(message);
                                    }
                                }
                                continue;
                            };
                            match signal {
                                V5Signal::SessionOffer(offer) => {
                                    if offer.client_device_id != device_id || v5::session_label(&offer.session_id) != session_id {
                                        continue;
                                    }
                                    let Some(key) = self.lookup_peer_identity_key(&device_id) else {
                                        continue;
                                    };
                                    if offer.client_ed25519_pub != key || strata_core::v5::signal::verify_offer_signature(&offer).is_err() {
                                        continue;
                                    }
                                    let (active_peer_id, active_sid) = active
                                        .as_ref()
                                        .map(|h| (h.peer.as_str(), h.session_id))
                                        .unzip();
                                    let (recorded_peer, recorded_sid, host_active_flag) = {
                                        let st = self.state.lock().unwrap();
                                        (st.active_peer.clone(), st.active_session_id, st.host_active)
                                    };
                                    let decision = decide_offer_arbitration(
                                        active_peer_id,
                                        active_sid.or(recorded_sid),
                                        recorded_peer.as_deref(),
                                        host_active_flag,
                                        self.server.store.telemetry().connected,
                                        true,
                                        &device_id,
                                        offer.session_id,
                                    );
                                    if decision == OfferArbitration::ResendCached {
                                        if let Some(cached) = active.as_ref() {
                                            if let Some(ans) = cached.answer_cache.lock().unwrap().clone() {
                                                if let Ok(reply) = encrypted_signal(&secret, &local, &device_id, &session_id, &V5Signal::SessionAnswer(ans)) {
                                                    let _ = commands.try_send(reply);
                                                }
                                            }
                                        }
                                        continue;
                                    }
                                    if decision == OfferArbitration::RejectBusyOther {
                                        if let Ok(ans) = strata_core::v5::signal::reject_offer(
                                            &offer,
                                            &self.server.store.identity(),
                                            "电脑正被其他设备远程控制中",
                                            strata_core::v5::signal::NatProfile {
                                                mapping: strata_core::v5::signal::Mapping::Cone,
                                                port_stride: None,
                                            },
                                            offer.initial_stream_profile.clone(),
                                        ) {
                                            if let Ok(reply) = encrypted_signal(&secret, &local, &device_id, &session_id, &V5Signal::SessionAnswer(ans)) {
                                                let _ = commands.try_send(reply);
                                            }
                                        }
                                        continue;
                                    }
                                    if decision == OfferArbitration::PreemptTakeover {
                                        tracing::info!(peer = %device_id, new_session = %session_id, "Device Space member taking over active session");
                                    }
                                    let new_device_name = self.device_display_name(&device_id);
                                    let close_cmds = commands.clone();
                                    let close_code = secret.code();
                                    let close_local = local.clone();
                                    let close_peer = device_id.clone();
                                    let close_label = session_id.clone();
                                    let close_sid = offer.session_id;
                                    let on_preempt: Box<dyn FnOnce(&str) + Send> = Box::new(move |taker| {
                                        if let Ok(close_secret) = GroupSecret::from_code(&close_code) {
                                            let close = V5Signal::SessionClose(strata_core::v5::signal::SessionClose {
                                                session_id: close_sid,
                                                reason: format!("session_taken_over:{taker}"),
                                            });
                                            if let Ok(reply) = encrypted_signal(&close_secret, &close_local, &close_peer, &close_label, &close) {
                                                let _ = close_cmds.try_send(reply);
                                            }
                                        }
                                    });
                                    let claim_result = self
                                        .claim_session_with_preempt(
                                            offer.session_id,
                                            device_id.clone(),
                                            &new_device_name,
                                            Some(on_preempt),
                                        )
                                        .await;
                                    let (claim, preempt_rx, abort_rx) = match claim_result {
                                        Ok(claimed) => claimed,
                                        Err(err) => {
                                            if let Ok(ans) = strata_core::v5::signal::reject_offer(
                                                &offer,
                                                &self.server.store.identity(),
                                                err.to_string(),
                                                strata_core::v5::signal::NatProfile {
                                                    mapping: strata_core::v5::signal::Mapping::Cone,
                                                    port_stride: None,
                                                },
                                                offer.initial_stream_profile.clone(),
                                            ) {
                                                if let Ok(reply) = encrypted_signal(&secret, &local, &device_id, &session_id, &V5Signal::SessionAnswer(ans)) {
                                                    let _ = commands.try_send(reply);
                                                }
                                            }
                                            continue;
                                        }
                                    };
                                    if active.take().is_some() {
                                        tasks.abort_all();
                                        while tasks.join_next().await.is_some() {}
                                    }
                                    let (updates, rx) = mpsc::channel(16);
                                    let answer_cache = Arc::new(Mutex::new(None));
                                    active = Some(v5::Active {
                                        peer: device_id.clone(),
                                        id: session_id.clone(),
                                        session_id: offer.session_id,
                                        updates,
                                        answer_cache: answer_cache.clone(),
                                    });
                                    tasks.spawn(v5::serve_offer(
                                        self.server.clone(), local.clone(), device_id, session_id,
                                        secret.code(), commands.clone(), rx, self.telemetry.clone(), self.topology.clone(), offer, key,
                                        answer_cache, claim, preempt_rx, abort_rx,
                                    ));
                                }
                                V5Signal::PunchUpdate(update) => {
                                    if let Some(host) = active.as_ref().filter(|host|
                                        host.peer == device_id && host.id == session_id && host.session_id == update.session_id
                                    ) {
                                        let _ = host.updates.try_send(update.candidates);
                                    }
                                }
                                V5Signal::SessionClose(close) => {
                                    if active.as_ref().is_some_and(|host|
                                        host.peer == device_id && host.id == session_id && host.session_id == close.session_id
                                    ) {
                                        tasks.abort_all();
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ended = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Ok(Err(error))) = ended {
                        tracing::info!("v5 group session ended: {error:#}");
                    }
                    if tasks.is_empty() {
                        active = None;
                    }
                }
            }
        }
        if active.is_some() || !tasks.is_empty() {
            tasks.shutdown().await;
        }
        hub_task.abort();
        Ok(())
    }
}

fn encrypted_signal(
    secret: &GroupSecret,
    sender: &str,
    recipient: &str,
    session: &str,
    signal: &impl Serialize,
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

    #[test]
    fn m3_space_export_reset_overwrite_guard_and_wol_eligibility() {
        let directory = std::env::temp_dir().join(format!("strata-m3-space-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let server = Arc::new(HostServer::new(HostStateStore::load_or_create(&path)));
        let group = DeviceGroup::new(server.clone());
        group.ensure_default_group().unwrap();

        let code_a = group.api("export", b"").unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(code_a, group.api("code", b"").unwrap()["code"]);

        let cfg = server.store.state().device_group.unwrap();
        server
            .store
            .update_group_member_key(&cfg.secret_dpapi, "known-peer", Some("dGVzdGtleQ=="))
            .unwrap();

        {
            let mut st = group.state.lock().unwrap();
            let card = |name: &str, os: &str, mac: Option<&str>| DeviceCard {
                name: name.into(),
                os: os.into(),
                gpu: "RTX 4060".into(),
                resolution: "2560x1440".into(),
                fingerprint: "fp".into(),
                device_code: None,
                identity_pub_b64: None,
                mac: mac.map(str::to_string),
                allow_direct: true,
            };
            st.devices.insert(
                "win-off-mac".into(),
                Device {
                    device_id: "win-off-mac".into(),
                    online: false,
                    card: card("Win-Desk", "Windows", Some("AA:BB:CC:DD:EE:FF")),
                },
            );
            st.devices.insert(
                "mac-off-mac".into(),
                Device {
                    device_id: "mac-off-mac".into(),
                    online: false,
                    card: card("MacBook", "macOS", Some("AA:BB:CC:DD:EE:11")),
                },
            );
            st.devices.insert(
                "win-off-nomac".into(),
                Device {
                    device_id: "win-off-nomac".into(),
                    online: false,
                    card: card("Win-NoMac", "Windows", None),
                },
            );
            st.devices.insert(
                "win-on-mac".into(),
                Device {
                    device_id: "win-on-mac".into(),
                    online: true,
                    card: card("Win-Online", "Windows", Some("AA:BB:CC:DD:EE:22")),
                },
            );
        }

        let lan_up = !lumadesk_net::discovery::collect_host_ip_inventory()
            .lan_ipv4s
            .is_empty();
        let status = group.api("status", b"").unwrap();
        let list = status["devices"].as_array().unwrap();
        let wol_of = |id: &str| {
            list.iter()
                .find(|d| d["device_id"] == id)
                .unwrap()["wol_eligible"]
                .as_bool()
                .unwrap()
        };
        assert_eq!(wol_of("win-off-mac"), lan_up);
        assert!(!wol_of("mac-off-mac"));
        assert!(!wol_of("win-off-nomac"));
        assert!(!wol_of("win-on-mac"));

        // Overwrite guard when joining a different room without mode
        let secret_b = GroupSecret::generate();
        let code_b = secret_b.code().to_string();
        let guard_res = group
            .api(
                "join",
                serde_json::to_vec(&json!({ "code": code_b, "allow_direct": true }))
                    .unwrap()
                    .as_slice(),
            )
            .unwrap();
        assert_eq!(guard_res["confirm_required"], true);
        assert_eq!(guard_res["existing_count"], 4);

        // Merge preserves existing member_keys
        let merge_res = group
            .api(
                "join",
                serde_json::to_vec(&json!({
                    "code": code_b,
                    "allow_direct": true,
                    "mode": "merge"
                }))
                .unwrap()
                .as_slice(),
            )
            .unwrap();
        assert_eq!(merge_res["ok"], true);
        assert_eq!(merge_res["merged"], true);
        assert_eq!(merge_res["previous_code"], code_a);
        assert_eq!(
            server
                .store
                .state()
                .device_group
                .unwrap()
                .member_keys
                .get("known-peer")
                .map(String::as_str),
            Some("dGVzdGtleQ==")
        );

        // One-click reset rotates secret code
        let reset_res = group.api("reset", b"{}").unwrap();
        let code_c = reset_res["code"].as_str().unwrap().to_owned();
        assert_ne!(code_c, code_b);
        assert_ne!(code_c, code_a);

        // Join accepts exported recovery JSON and sanitizes legacy fake worker domains
        let fake_recovery = json!({
            "code": code_a,
            "worker": "https://signal.strata-remote.workers.dev",
        })
        .to_string();
        let join_recovery_res = group
            .api(
                "join",
                serde_json::to_vec(&json!({
                    "code": fake_recovery,
                    "allow_direct": true,
                    "mode": "switch"
                }))
                .unwrap()
                .as_slice(),
            )
            .unwrap();
        assert_eq!(join_recovery_res["ok"], true);
        assert_eq!(join_recovery_res["code"], code_a);
        assert_eq!(join_recovery_res["worker"], "");

        // Join accepts strata://join URI with custom worker
        let uri_join = format!(
            "strata://join?code={}&worker=https%3A%2F%2Fcustom-signal.workers.dev",
            code_b
        );
        let uri_res = group
            .api(
                "join",
                serde_json::to_vec(&json!({
                    "code": uri_join,
                    "allow_direct": true,
                    "mode": "switch"
                }))
                .unwrap()
                .as_slice(),
            )
            .unwrap();
        assert_eq!(uri_res["ok"], true);
        assert_eq!(uri_res["code"], code_b);
        assert_eq!(uri_res["worker"], "https://custom-signal.workers.dev");

        // SessionOffer key lookup falls back to in-memory card identity key before member_keys persists
        let runtime_peer_key = [0x42u8; 32];
        let runtime_peer_b64 = base64::engine::general_purpose::STANDARD.encode(runtime_peer_key);
        group.state.lock().unwrap().devices.insert(
            "fresh-peer".into(),
            Device {
                device_id: "fresh-peer".into(),
                online: true,
                card: DeviceCard {
                    name: "Fresh-Phone".into(),
                    os: "iOS".into(),
                    gpu: "GPU".into(),
                    resolution: "2560x1440".into(),
                    fingerprint: "fp-fresh".into(),
                    device_code: None,
                    identity_pub_b64: Some(runtime_peer_b64),
                    mac: None,
                    allow_direct: true,
                },
            },
        );
        assert_eq!(
            group.lookup_peer_identity_key("fresh-peer"),
            Some(runtime_peer_key)
        );

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn v5_0_3_offer_arbitration_option1_and_isolation() {
        let sid1 = [1u8; 16];
        let sid2 = [2u8; 16];
        assert_eq!(
            decide_offer_arbitration(Some("phone-a"), Some(sid1), Some("phone-a"), true, true, true, "phone-a", sid1),
            OfferArbitration::ResendCached
        );
        assert_eq!(
            decide_offer_arbitration(Some("phone-a"), Some(sid1), Some("phone-a"), true, true, true, "phone-a", sid2),
            OfferArbitration::PreemptTakeover
        );
        assert_eq!(
            decide_offer_arbitration(None, None, Some("phone-a"), true, false, true, "phone-a", sid2),
            OfferArbitration::PreemptTakeover
        );
        // Option 1: same-space device phone-b can preempt and take over phone-a
        assert_eq!(
            decide_offer_arbitration(Some("phone-a"), Some(sid1), Some("phone-a"), true, false, true, "phone-b", sid2),
            OfferArbitration::PreemptTakeover
        );
        // Option 1: non-group stranger is strictly rejected when busy
        assert_eq!(
            decide_offer_arbitration(Some("phone-a"), Some(sid1), Some("phone-a"), true, false, false, "stranger", sid2),
            OfferArbitration::RejectBusyOther
        );
        assert_eq!(
            decide_offer_arbitration(None, None, None, false, false, false, "phone-b", sid2),
            OfferArbitration::AcceptFresh
        );

        let directory = std::env::temp_dir().join(format!("strata-v502-dg-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let server = Arc::new(HostServer::new(HostStateStore::load_or_create(&path)));
        let group = DeviceGroup::new(server.clone());
        group.ensure_default_group().unwrap();
        let valid_code = group.api("code", b"").unwrap()["code"].as_str().unwrap().to_owned();

        // Temporary assist QR JSON with assist_only: true must NEVER join the Device Space even if group_code present
        let temp_qr = json!({
            "v": 1,
            "host_id": "pc-1",
            "device_code": "123456789",
            "pin": "654321",
            "assist_only": true,
            "group_code": valid_code,
        })
        .to_string();
        assert!(
            group
                .api(
                    "join",
                    serde_json::to_vec(&json!({ "code": temp_qr, "allow_direct": true }))
                        .unwrap()
                        .as_slice()
                )
                .is_err(),
            "assist_only QR payload must never join Device Space"
        );

        // allow_direct: false Windows card cannot be WoL-eligible even when offline with MAC
        {
            let mut st = group.state.lock().unwrap();
            st.devices.insert(
                "ctrl-only-win".into(),
                Device {
                    device_id: "ctrl-only-win".into(),
                    online: false,
                    card: DeviceCard {
                        name: "CtrlOnly".into(),
                        os: "Windows".into(),
                        gpu: "".into(),
                        resolution: "".into(),
                        fingerprint: "fp".into(),
                        device_code: None,
                        identity_pub_b64: None,
                        mac: Some("AA:BB:CC:DD:EE:FF".into()),
                        allow_direct: false,
                    },
                },
            );
        }
        let status = group.api("status", b"").unwrap();
        let dev = status["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device_id"] == "ctrl-only-win")
            .unwrap();
        assert_eq!(dev["allow_direct"], false);
        assert_eq!(dev["card"]["allow_direct"], false);
        assert_eq!(dev["wol_eligible"], false);

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    async fn v5_1_0_group_status_exposes_live_hub_state_and_error() {
        let directory = std::env::temp_dir().join(format!("strata-v510-hub-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("host_config.json");
        let server = Arc::new(HostServer::new(HostStateStore::load_or_create(&path)));
        let group = DeviceGroup::new(server);

        let unconfigured = group.api("status", b"").unwrap();
        assert_eq!(unconfigured["configured"], false);
        assert_eq!(unconfigured["hub_state"], "disconnected");
        assert!(unconfigured["hub_error"].is_null());

        group.ensure_default_group().unwrap();
        let initial = group.api("status", b"").unwrap();
        assert_eq!(initial["configured"], true);
        assert_eq!(initial["hub_state"], "connecting");
        assert!(initial["hub_error"].is_null());

        {
            let mut st = group.state.lock().unwrap();
            st.connected = false;
            st.hub_state = "error".into();
            st.hub_error = Some("DNS 解析失败或域名被阻断".into());
        }
        let errored = group.api("status", b"").unwrap();
        assert_eq!(errored["hub_state"], "error");
        assert_eq!(errored["hub_error"], "DNS 解析失败或域名被阻断");

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OfferArbitration {
    ResendCached,
    PreemptTakeover,
    RejectBusyOther,
    AcceptFresh,
}

fn decide_offer_arbitration(
    active_peer: Option<&str>,
    active_session: Option<[u8; 16]>,
    recorded_peer: Option<&str>,
    host_active: bool,
    telemetry_connected: bool,
    is_group_member: bool,
    incoming_peer: &str,
    incoming_session: [u8; 16],
) -> OfferArbitration {
    if active_peer == Some(incoming_peer) && active_session == Some(incoming_session) {
        return OfferArbitration::ResendCached;
    }
    if host_active || active_peer.is_some() || recorded_peer.is_some() || telemetry_connected {
        if is_group_member {
            return OfferArbitration::PreemptTakeover;
        }
        return OfferArbitration::RejectBusyOther;
    }
    OfferArbitration::AcceptFresh
}

impl DeviceGroup {
    /// Looks up a peer's Ed25519 public key from persisted `member_keys`, falling back
    /// to live in-memory `devices` cards so newly joined peers can connect immediately.
    fn lookup_peer_identity_key(&self, device_id: &str) -> Option<[u8; 32]> {
        if let Some(key) = self
            .server
            .store
            .state()
            .device_group
            .and_then(|group| group.member_keys.get(device_id).and_then(|key| v5::decode_key(key)))
        {
            return Some(key);
        }
        let card_key_b64 = self
            .state
            .lock()
            .unwrap()
            .devices
            .get(device_id)
            .and_then(|dev| dev.card.identity_pub_b64.clone());
        card_key_b64.as_deref().and_then(v5::decode_key)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Ok(hi), Ok(lo)) = (
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 2]).unwrap_or(""), 16),
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 2..i + 3]).unwrap_or(""), 16),
            ) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses plain `STRATA-GRP-...`, exported recovery JSON (`{"code","worker"}`),
/// pairing JSON (`PairingQrPayload`), or `strata://join?code=...&worker=...`.
fn parse_join_input(raw_code: &str, explicit_worker: &str) -> (String, Option<String>) {
    let trimmed = raw_code.trim();
    let explicit_clean = sanitize_worker_url(explicit_worker);
    let explicit_opt = (!explicit_clean.is_empty()).then_some(explicit_clean);

    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if val.get("assist_only").and_then(Value::as_bool).unwrap_or(false) {
                return (String::new(), None);
            }
            let code = val
                .get("code")
                .or_else(|| val.get("group_code"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(trimmed)
                .to_string();
            let json_worker = val
                .get("worker")
                .or_else(|| val.get("group_worker"))
                .and_then(Value::as_str)
                .map(sanitize_worker_url);
            return (code, explicit_opt.or(json_worker));
        }
    }

    if trimmed.to_ascii_lowercase().starts_with("strata://") {
        if let Some((_, query)) = trimmed.split_once('?') {
            let mut extracted_code = None;
            let mut extracted_worker = None;
            for pair in query.split('&') {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let decoded = percent_decode(v).trim().to_string();
                match k {
                    "code" | "group_code" if !decoded.is_empty() => extracted_code = Some(decoded),
                    "worker" | "group_worker" => extracted_worker = Some(sanitize_worker_url(&decoded)),
                    _ => {}
                }
            }
            if let Some(code) = extracted_code {
                return (code, explicit_opt.or(extracted_worker));
            }
        }
    }

    (trimmed.to_string(), explicit_opt)
}
