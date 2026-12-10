use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

use anyhow::{anyhow, Result};
use base64::Engine as _;
use lumadesk_proto::crypto::{hash_password, verify_password, HostIdentity};
use lumadesk_proto::DEFAULT_MEDIA_PORT;
use rand::Rng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dpapi::{protect_bytes_b64, unprotect_bytes_b64};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub client_id: String,
    pub client_name: String,
    #[serde(default)]
    pub platform: String,
    pub auth_token: String,
    pub paired_at_unix: u64,
    #[serde(default)]
    pub last_seen_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp_unix: u64,
    pub event: String,
    pub peer: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostSettings {
    #[serde(default = "default_media_port")]
    pub media_port: u16,
    #[serde(default = "default_theme")]
    pub theme: String, // "light" | "dark" | "system"
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub show_bottom_bar: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_codec")]
    pub default_codec: String, // "hevc" | "h264"
    #[serde(default = "default_quality_preset")]
    pub quality_preset: String, // "fluent" | "hd" | "uhd" | "bluray" | "original"
    #[serde(default = "default_max_fps")]
    pub max_fps: u32,
    #[serde(default = "default_bitrate")]
    pub default_bitrate_kbps: u32,
    #[serde(default = "default_true")]
    pub full_range_sdr: bool,
    #[serde(default = "default_true")]
    pub hardware_cursor: bool,
    #[serde(default)]
    pub true_color_444: bool,
    #[serde(default)]
    pub hdr_enabled: bool,
    #[serde(default = "default_true")]
    pub allow_remote_control: bool,
    #[serde(default)]
    pub require_manual_approval: bool,
    #[serde(default = "default_true")]
    pub allow_input_control: bool,
    #[serde(default = "default_true")]
    pub allow_file_transfer: bool,
    #[serde(default = "default_true")]
    pub allow_clipboard: bool,
    #[serde(default = "default_true")]
    pub allow_terminal: bool,
    #[serde(default = "default_true")]
    pub auto_en_ime_in_game: bool,
    #[serde(default)]
    pub client_lock_enabled: bool,
    #[serde(default)]
    pub lock_on_disconnect: bool,
    #[serde(default = "default_privacy_mode")]
    pub privacy_mode: String, // "off" | "black" | "wallpaper"
    #[serde(default)]
    pub custom_wallpaper_path: Option<String>,
    #[serde(default = "default_true")]
    pub fec_enabled: bool,
    #[serde(default = "default_true")]
    pub audio_enabled: bool,
    #[serde(default)]
    pub host_mute_enabled: bool,
    #[serde(default)]
    pub mic_passthrough: bool,
    #[serde(default)]
    pub mic_target_device_id: String,
    #[serde(default = "default_true")]
    pub mic_auto_default: bool,
    #[serde(default)]
    pub mic_direct_speaker_fallback: bool,
    #[serde(default)]
    pub use_fixed_pin: bool,
    #[serde(default)]
    pub fixed_pin_hash: Option<String>,
    #[serde(default)]
    pub fixed_pin_dpapi_b64: String,
    #[serde(default = "default_save_dir")]
    pub file_save_dir: String,
    #[serde(default = "default_signaling_mode")]
    pub signaling_mode: String, // "emqx_cn_e2ee" | "cloudflare_custom" | "github_gist" | "direct_only"
    #[serde(default)]
    pub custom_signaling_url: String,
    #[serde(default = "default_stun_servers")]
    pub stun_servers: Vec<String>,
    #[serde(default = "default_true")]
    pub upnp_enabled: bool,
    // Stage 4 (Route 3A · BYOR): Optional user-owned TURN relay (zero author cost, DPAPI-encrypted)
    #[serde(default = "default_turn_mode")]
    pub turn_mode: String, // "off" | "cloudflare" | "custom"
    #[serde(default)]
    pub cf_turn_key_id: String,
    #[serde(default)]
    pub cf_turn_api_token_dpapi_b64: String,
    #[serde(default)]
    pub turn_server_url: String,
    #[serde(default)]
    pub turn_username: String,
    #[serde(default)]
    pub turn_credential_dpapi_b64: String,
}

fn default_media_port() -> u16 { DEFAULT_MEDIA_PORT }

#[derive(Deserialize)]
pub struct TurnConfigPatch {
    pub turn_mode: String,
    cf_turn_key_id: Option<String>,
    cf_api_token: Option<String>,
    turn_server_url: Option<String>,
    turn_username: Option<String>,
    turn_credential: Option<String>,
}
fn default_theme() -> String { "light".to_string() }
fn default_true() -> bool { true }
fn default_codec() -> String { "hevc".to_string() }
fn default_quality_preset() -> String { "original".to_string() }
fn default_max_fps() -> u32 { 120 }
fn default_bitrate() -> u32 { 24_000 }
fn default_privacy_mode() -> String { "off".to_string() }
fn default_signaling_mode() -> String { "emqx_cn_e2ee".to_string() }
fn default_turn_mode() -> String { "off".to_string() }
fn default_stun_servers() -> Vec<String> {
    vec![
        "stun.douyucdn.cn:18000".into(),
        "stun.hitv.com:3478".into(),
        "stun.chat.bilibili.com:3478".into(),
        "stun.miwifi.com:3478".into(),
        "stun.l.google.com:19302".into(),
    ]
}
fn default_save_dir() -> String {
    std::env::var("USERPROFILE")
        .map(|p| format!("{p}\\Downloads\\Strata"))
        .unwrap_or_else(|_| "C:\\Downloads\\Strata".to_string())
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            media_port: default_media_port(),
            theme: default_theme(),
            minimize_to_tray: true,
            show_bottom_bar: true,
            auto_start: false,
            default_codec: default_codec(),
            quality_preset: default_quality_preset(),
            max_fps: default_max_fps(),
            default_bitrate_kbps: default_bitrate(),
            full_range_sdr: true,
            hardware_cursor: true,
            true_color_444: false,
            hdr_enabled: false,
            allow_remote_control: true,
            require_manual_approval: false,
            allow_input_control: true,
            allow_file_transfer: true,
            allow_clipboard: true,
            allow_terminal: true,
            auto_en_ime_in_game: true,
            client_lock_enabled: false,
            lock_on_disconnect: false,
            privacy_mode: default_privacy_mode(),
            custom_wallpaper_path: None,
            fec_enabled: true,
            audio_enabled: true,
            host_mute_enabled: false,
            mic_passthrough: false,
            mic_target_device_id: String::new(),
            mic_auto_default: true,
            mic_direct_speaker_fallback: false,
            use_fixed_pin: false,
            fixed_pin_hash: None,
            fixed_pin_dpapi_b64: String::new(),
            file_save_dir: default_save_dir(),
            signaling_mode: default_signaling_mode(),
            custom_signaling_url: String::new(),
            stun_servers: default_stun_servers(),
            upnp_enabled: true,
            turn_mode: default_turn_mode(),
            cf_turn_key_id: String::new(),
            cf_turn_api_token_dpapi_b64: String::new(),
            turn_server_url: String::new(),
            turn_username: String::new(),
            turn_credential_dpapi_b64: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceGroupConfig {
    pub secret_dpapi: String,
    pub worker: String,
    pub allow_direct: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub member_keys: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedHostState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_group: Option<DeviceGroupConfig>,
    #[serde(default = "default_schema_ver")]
    pub schema_version: u32,
    pub host_id: String,
    #[serde(default = "generate_device_code")]
    pub device_code: String,
    pub host_name: String,
    #[serde(default)]
    pub identity_ed25519_pub_b64: String,
    #[serde(default)]
    pub identity_ed25519_priv_dpapi_b64: String,
    pub pin: String,
    pub paired_devices: Vec<PairedDevice>,
    pub settings: HostSettings,
}

fn default_schema_ver() -> u32 { 3 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTransport {
    Direct,
    Relay,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamTelemetry {
    pub connected: bool,
    pub transport: Option<SessionTransport>,
    pub client_name: Option<String>,
    pub client_addr: Option<String>,
    pub codec: String,
    pub encoder_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub bitrate_mbps: f32,
    pub encode_ms: f32,
    pub rtt_ms: f32,
    pub loss_pct: f32,
    pub jitter_ms: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkHealth {
    pub has_global_ipv6: bool,
    #[serde(default)]
    pub wan_verification: WanVerification,
    pub bonjour_active: bool,
    pub tun_proxy_detected: bool,
    pub virtual_audio_sink: Option<String>,
    pub ipv6_diagnostic: String,
    pub stun_public_addr: Option<String>,
    pub nat_type: String,
    #[serde(default)]
    pub signaling_online: bool,
    #[serde(default)]
    pub mesh_ips: Vec<String>,
    #[serde(default)]
    pub primary_mac: Option<String>,
    #[serde(default)]
    pub turn_relay_active: bool,
    pub turn_transport: Option<String>,
    #[serde(default)]
    pub turn_relay_addr: Option<String>,
    #[serde(default)]
    pub supports_hdr10: bool,
    #[serde(default)]
    pub supports_yuv444: bool,
    #[serde(default)]
    pub firewall_rule_ok: bool,
    #[serde(default)]
    pub ipv6_binding_disabled: bool,
    #[serde(default)]
    pub upnp_public_addr: Option<String>,
    #[serde(default)]
    pub tun_bypass_active: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WanVerification {
    #[default]
    Unverified,
    Verified,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostRuntimeSnapshot {
    pub host_id: String,
    pub device_code: String,
    pub host_name: String,
    pub identity_fingerprint: String,
    pub pin: String,
    pub has_fixed_pin: bool,
    pub lan_ips: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub gpu_name: String,
    pub displays: Vec<lumadesk_proto::control::DisplayInfo>,
    pub settings: HostSettings,
    pub paired_devices: Vec<PairedDevice>,
    pub telemetry: StreamTelemetry,
    pub network_health: NetworkHealth,
    pub audit_recent: Vec<AuditEvent>,
    pub qr_payload_json: String,
    pub qr_svg: String,
}

pub fn generate_pin() -> String {
    let mut rng = rand::thread_rng();
    format!("{:06}", rng.gen_range(0..1_000_000))
}

pub fn generate_device_code() -> String {
    let mut rng = rand::thread_rng();
    format!("{:09}", rng.gen_range(100_000_000..999_999_999))
}

fn default_host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "My-Windows-PC".to_string())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct HostStateStore {
    path: PathBuf,
    inner: Arc<RwLock<PersistedHostState>>,
    identity: Arc<HostIdentity>,
    telemetry: Arc<RwLock<StreamTelemetry>>,
    input_revocations: Arc<watch::Sender<u64>>,
    terminal_revocations: Arc<watch::Sender<u64>>,
    state_watch: Arc<watch::Sender<u64>>,
    audit_log: Arc<RwLock<VecDeque<AuditEvent>>>,
}

impl HostStateStore {
    pub fn load_or_create(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let mut state = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<PersistedHostState>(&s).ok())
            .unwrap_or_else(|| PersistedHostState {
                device_group: None,
                schema_version: 3,
                host_id: Uuid::new_v4().to_string(),
                device_code: generate_device_code(),
                host_name: default_host_name(),
                identity_ed25519_pub_b64: String::new(),
                identity_ed25519_priv_dpapi_b64: String::new(),
                pin: generate_pin(),
                paired_devices: Vec::new(),
                settings: HostSettings::default(),
            });

        if state.device_code.len() != 9 {
            state.device_code = generate_device_code();
        }
        state.schema_version = 3;
        state.settings.custom_signaling_url =
            lumadesk_proto::signaling::sanitize_worker_url(&state.settings.custom_signaling_url);
        if let Some(group) = state.device_group.as_mut() {
            group.worker = lumadesk_proto::signaling::sanitize_worker_url(&group.worker);
        }

        // Restore or generate DPAPI-protected Ed25519 host identity keypair
        let identity = if !state.identity_ed25519_priv_dpapi_b64.is_empty() {
            unprotect_bytes_b64(&state.identity_ed25519_priv_dpapi_b64)
                .ok()
                .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
                .map(HostIdentity::from_seed)
                .unwrap_or_else(HostIdentity::generate)
        } else {
            HostIdentity::generate()
        };

        state.identity_ed25519_pub_b64 =
            base64::engine::general_purpose::STANDARD.encode(identity.public_bytes());
        if let Ok(sealed) = protect_bytes_b64(&identity.seed_bytes()) {
            state.identity_ed25519_priv_dpapi_b64 = sealed;
        }

        let store = Self {
            path,
            inner: Arc::new(RwLock::new(state)),
            identity: Arc::new(identity),
            telemetry: Arc::new(RwLock::new(StreamTelemetry::default())),
            input_revocations: Arc::new(watch::Sender::new(0)),
            terminal_revocations: Arc::new(watch::Sender::new(0)),
            state_watch: Arc::new(watch::Sender::new(0)),
            audit_log: Arc::new(RwLock::new(VecDeque::with_capacity(200))),
        };
        let _ = store.save();
        store
    }

    pub fn identity(&self) -> &HostIdentity {
        &self.identity
    }

    pub fn save(&self) -> Result<()> {
        let guard = self.inner.read().unwrap();
        self.write_state(&guard)
    }

    fn write_state(&self, state: &PersistedHostState) -> Result<()> {
        let json = serde_json::to_vec_pretty(state)?;
        let tmp = self.path.with_extension(format!("json.{}.tmp", Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let result = file.write_all(&json).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| std::fs::rename(&tmp, &self.path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result.map_err(Into::into)
    }

    pub fn state(&self) -> PersistedHostState {
        self.inner.read().unwrap().clone()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
    }

    fn notify_state_changed(&self) {
        self.state_watch.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn save_device_group(&self, group: Option<DeviceGroupConfig>) -> Result<()> {
        let mut current = self.inner.write().unwrap();
        let mut updated = current.clone();
        updated.device_group = group;
        self.write_state(&updated)?;
        *current = updated;
        Ok(())
    }

    pub fn update_group_member_key(&self, group_secret_dpapi: &str, device: &str, key: Option<&str>) -> Result<()> {
        let mut current = self.inner.write().unwrap();
        let Some(group) = current.device_group.as_ref() else { return Ok(()); };
        if group.secret_dpapi != group_secret_dpapi { return Ok(()); }
        let changed = match key {
            Some(_) => !group.member_keys.contains_key(device) && group.member_keys.len() < 128,
            None => group.member_keys.contains_key(device),
        };
        if !changed { return Ok(()); }
        let mut updated = current.clone();
        let keys = &mut updated.device_group.as_mut().unwrap().member_keys;
        match key {
            Some(key) => { keys.insert(device.into(), key.into()); }
            None => { keys.remove(device); }
        }
        self.write_state(&updated)?;
        *current = updated;
        Ok(())
    }

    pub fn settings(&self) -> HostSettings {
        self.inner.read().unwrap().settings.clone()
    }

    pub(crate) fn input_epoch_if_allowed(&self) -> Option<u64> {
        let state = self.inner.read().unwrap();
        state
            .settings
            .allow_input_control
            .then(|| *self.input_revocations.borrow())
    }

    pub(crate) fn watch_input_revocations(&self) -> watch::Receiver<u64> {
        self.input_revocations.subscribe()
    }

    pub fn terminal_epoch_if_allowed(&self) -> Option<u64> {
        let state = self.inner.read().unwrap();
        state.settings.allow_terminal.then(|| *self.terminal_revocations.borrow())
    }

    fn record_permission_revocations(&self, previous: &HostSettings, settings: &HostSettings) {
        if previous.allow_input_control && !settings.allow_input_control {
            self.input_revocations.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
        if previous.allow_terminal && !settings.allow_terminal {
            self.terminal_revocations.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
    }

    pub fn telemetry(&self) -> StreamTelemetry {
        self.telemetry.read().unwrap().clone()
    }

    pub fn update_telemetry<F: FnOnce(&mut StreamTelemetry)>(&self, f: F) {
        let mut g = self.telemetry.write().unwrap();
        f(&mut g);
    }

    pub fn record_audit(&self, event: impl Into<String>, peer: impl Into<String>, detail: impl Into<String>) {
        let mut g = self.audit_log.write().unwrap();
        if g.len() >= 200 {
            g.pop_front();
        }
        g.push_back(AuditEvent {
            timestamp_unix: now_unix(),
            event: event.into(),
            peer: peer.into(),
            detail: detail.into(),
        });
    }

    pub fn recent_audit(&self, limit: usize) -> Vec<AuditEvent> {
        let g = self.audit_log.read().unwrap();
        g.iter().rev().take(limit).cloned().collect()
    }

    pub fn refresh_pin(&self) -> String {
        let new_pin = generate_pin();
        {
            let mut g = self.inner.write().unwrap();
            g.pin = new_pin.clone();
        }
        let _ = self.save();
        self.notify_state_changed();
        new_pin
    }

    pub fn consume_v5_pin(&self, pin: &str) -> bool {
        let input = pin.trim();
        if input.is_empty() {
            return false;
        }
        let mut current = self.inner.write().unwrap();
        if current.settings.use_fixed_pin {
            if let Some(ref hash) = current.settings.fixed_pin_hash {
                if verify_password(input, hash) {
                    return true;
                }
            }
        }
        if current.pin != input {
            return false;
        }
        let mut updated = current.clone();
        while updated.pin == input {
            updated.pin = generate_pin();
        }
        if self.write_state(&updated).is_err() {
            return false;
        }
        *current = updated;
        drop(current);
        self.notify_state_changed();
        true
    }

    pub fn fixed_pin_plaintext(&self) -> Option<String> {
        let g = self.inner.read().unwrap();
        if !g.settings.use_fixed_pin || g.settings.fixed_pin_dpapi_b64.is_empty() {
            return None;
        }
        let bytes = unprotect_bytes_b64(&g.settings.fixed_pin_dpapi_b64).ok()?;
        let pin = String::from_utf8(bytes).ok()?;
        let trimmed = pin.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    pub fn set_fixed_pin(&self, plain_pin: &str) {
        let trimmed = plain_pin.trim();
        let hashed = hash_password(trimmed);
        let dpapi_b64 = protect_bytes_b64(trimmed.as_bytes()).unwrap_or_default();
        {
            let mut g = self.inner.write().unwrap();
            g.settings.use_fixed_pin = true;
            g.settings.fixed_pin_hash = Some(hashed);
            g.settings.fixed_pin_dpapi_b64 = dpapi_b64;
        }
        let _ = self.save();
        self.notify_state_changed();
    }

    pub fn update_settings(&self, mut settings: HostSettings) {
        {
            let mut g = self.inner.write().unwrap();
            // Preserve stored fixed_pin_hash & DPAPI secrets unless explicitly replaced
            if settings.fixed_pin_hash.is_none() {
                settings.fixed_pin_hash = g.settings.fixed_pin_hash.clone();
            }
            if settings.fixed_pin_dpapi_b64.is_empty() {
                settings.fixed_pin_dpapi_b64 = g.settings.fixed_pin_dpapi_b64.clone();
            }
            if settings.cf_turn_api_token_dpapi_b64.is_empty() {
                settings.cf_turn_api_token_dpapi_b64 = g.settings.cf_turn_api_token_dpapi_b64.clone();
            }
            if settings.turn_credential_dpapi_b64.is_empty() {
                settings.turn_credential_dpapi_b64 = g.settings.turn_credential_dpapi_b64.clone();
            }
            self.record_permission_revocations(&g.settings, &settings);
            g.settings = settings;
        }
        let _ = self.save();
        self.notify_state_changed();
    }

    /// Applies and persists a UI patch before publishing it to running sessions.
    pub fn save_settings_patch(
        &self,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<(HostSettings, HostSettings)> {
        let mut guard = self.inner.write().unwrap();
        let previous = guard.settings.clone();
        let mut fields = serde_json::to_value(&previous)?;
        let fields_map = fields.as_object_mut().ok_or_else(|| anyhow!("invalid host settings"))?;
        for (key, value) in patch {
            if matches!(
                key.as_str(),
                "fixed_pin_hash"
                    | "fixed_pin_dpapi_b64"
                    | "cf_turn_api_token_dpapi_b64"
                    | "turn_credential_dpapi_b64"
            ) || !fields_map.contains_key(&key)
            {
                return Err(anyhow!("field cannot be saved by the settings patch: {key}"));
            }
            fields_map.insert(key, value);
        }
        let settings: HostSettings = serde_json::from_value(fields)?;
        let mut persisted = guard.clone();
        persisted.settings = settings.clone();
        self.write_state(&persisted)?;
        self.record_permission_revocations(&previous, &settings);
        guard.settings = settings.clone();
        drop(guard);
        self.notify_state_changed();
        Ok((previous, settings))
    }

    /// Persists the relay mode, settings and DPAPI credentials as one update.
    pub fn save_turn_config(&self, patch: TurnConfigPatch) -> Result<()> {
        let mut guard = self.inner.write().unwrap();
        let mut persisted = guard.clone();
        let settings = &mut persisted.settings;
        settings.turn_mode = patch.turn_mode;
        if settings.turn_mode != "off" {
            for (value, current) in [
                (patch.cf_turn_key_id, &mut settings.cf_turn_key_id),
                (patch.turn_server_url, &mut settings.turn_server_url),
                (patch.turn_username, &mut settings.turn_username),
            ] {
                if let Some(value) = value {
                    *current = value.trim().to_owned();
                }
            }
            for (value, sealed) in [
                (patch.cf_api_token, &mut settings.cf_turn_api_token_dpapi_b64),
                (patch.turn_credential, &mut settings.turn_credential_dpapi_b64),
            ] {
                if let Some(text) = value.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
                    *sealed = protect_bytes_b64(text.as_bytes())?;
                }
            }
        }
        self.write_state(&persisted)?;
        guard.settings = persisted.settings;
        drop(guard);
        self.notify_state_changed();
        Ok(())
    }

    /// Decrypts the active BYOR TURN provider specification via Windows DPAPI.
    pub fn resolved_turn_spec(&self) -> crate::turn::TurnProviderSpec {
        let st = self.state().settings;
        if !matches!(st.turn_mode.as_str(), "custom" | "cloudflare" | "auto") {
            return crate::turn::TurnProviderSpec::Off;
        }
        let credential = unprotect_bytes_b64(&st.turn_credential_dpapi_b64)
            .ok().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default();
        let valid_custom = crate::turn::parse_turn_udp_host_port(&st.turn_server_url)
            .is_ok_and(|(_, port)| port != 0);
        if valid_custom
            && (st.turn_mode == "custom" || (!st.turn_username.trim().is_empty() && !credential.trim().is_empty()))
        {
            return crate::turn::TurnProviderSpec::Custom {
                turn_url: st.turn_server_url.trim().to_string(),
                username: st.turn_username.trim().to_string(),
                credential: credential.trim().to_string(),
            };
        }
        let token = unprotect_bytes_b64(&st.cf_turn_api_token_dpapi_b64)
            .ok().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default();
        if matches!(st.turn_mode.as_str(), "auto" | "cloudflare")
            && !st.cf_turn_key_id.trim().is_empty() && !token.trim().is_empty()
        {
            crate::turn::TurnProviderSpec::Cloudflare {
                key_id: st.cf_turn_key_id.trim().to_string(),
                api_token: token.trim().to_string(),
            }
        } else {
            crate::turn::TurnProviderSpec::Off
        }
    }

    pub fn set_host_name(&self, name: String) {
        if name.trim().is_empty() {
            return;
        }
        {
            let mut g = self.inner.write().unwrap();
            g.host_name = name.trim().to_string();
        }
        let _ = self.save();
    }

    pub fn verify_token(&self, client_id: &str, token: &str) -> bool {
        let g = self.inner.read().unwrap();
        g.paired_devices
            .iter()
            .any(|d| d.client_id == client_id && d.auth_token == token)
    }

    pub fn verify_pin(&self, pin: &str) -> bool {
        let input = pin.trim();
        if input.is_empty() {
            return false;
        }
        let g = self.inner.read().unwrap();
        if g.pin == input {
            return true;
        }
        if g.settings.use_fixed_pin {
            if let Some(ref hash) = g.settings.fixed_pin_hash {
                return verify_password(input, hash);
            }
        }
        false
    }

    pub fn register_paired_device(
        &self,
        client_id: String,
        client_name: String,
        platform: String,
    ) -> String {
        let token = Uuid::new_v4().to_string().replace('-', "");
        let now = now_unix();
        {
            let mut g = self.inner.write().unwrap();
            g.paired_devices.retain(|d| d.client_id != client_id);
            g.paired_devices.push(PairedDevice {
                client_id,
                client_name,
                platform,
                auth_token: token.clone(),
                paired_at_unix: now,
                last_seen_unix: now,
            });
        }
        let _ = self.save();
        token
    }

    pub(crate) fn revoke_device(&self, client_id: &str) -> Result<()> {
        let mut guard = self.inner.write().unwrap();
        let mut persisted = guard.clone();
        persisted.paired_devices.retain(|device| device.client_id != client_id);
        if persisted.paired_devices.len() != guard.paired_devices.len() {
            self.write_state(&persisted)?;
            guard.paired_devices = persisted.paired_devices;
        }
        Ok(())
    }

    /// Exports sanitized JSON diagnostics (zero PINs, zero tokens, zero private keys).
    pub fn export_sanitized_diagnostics(&self, health: &NetworkHealth) -> String {
        let st = self.state();
        let report = serde_json::json!({
            "schema_version": st.schema_version,
            "host_id": st.host_id,
            "device_code": st.device_code,
            "host_name": st.host_name,
            "identity_fingerprint": self.identity.fingerprint(),
            "paired_count": st.paired_devices.len(),
            "telemetry": self.telemetry(),
            "network_health": health,
            "settings_sanitized": {
                "media_port": st.settings.media_port,
                "codec": st.settings.default_codec,
                "max_fps": st.settings.max_fps,
                "full_range_sdr": st.settings.full_range_sdr,
                "hardware_cursor": st.settings.hardware_cursor,
                "privacy_mode": st.settings.privacy_mode,
                "host_mute_enabled": st.settings.host_mute_enabled,
                "signaling_mode": st.settings.signaling_mode,
            },
            "recent_audit": self.recent_audit(50),
            "recent_logs": crate::logging::read_recent_logs_sanitized(16384),
        });
        serde_json::to_string_pretty(&report).unwrap_or_default()
    }
}
