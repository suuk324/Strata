#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine as _;
use lumadesk_capture::{capture_desktop_thumbnail_jpeg, enumerate_displays};
use lumadesk_net::discovery::{
    collect_host_ip_inventory, detect_virtual_audio_sink, evaluate_network_health,
};
use lumadesk_net::logging::{default_appdata_dir, default_logs_dir, RollingLogWriter};
use lumadesk_net::server::{ConnectivitySelfTestError, RevokeDeviceError};
use lumadesk_net::{DisconnectError, HostRuntimeSnapshot, HostServer, HostStateStore};
use lumadesk_proto::control::PairingQrPayload;
use lumadesk_proto::PROTOCOL_VERSION;
use qrcode::render::svg;
use qrcode::QrCode;
use tracing::{error, info, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MessageBoxW, SetForegroundWindow, ShowWindow, MB_ICONERROR, MB_OK, SW_RESTORE,
};

const UI_HTML: &str = include_str!("ui.html");
const BRAND_ICON_64_PNG: &[u8] = include_bytes!("../assets/strata_64.png");
const TRAY_ICON_32_RGBA: &[u8] = include_bytes!("../assets/tray_icon_32x32.rgba");

struct SingleInstanceGuard {
    _handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Ensures only one Strata Host GUI process runs per user session.
    /// If already running, brings the existing window to the foreground and returns `None`.
    fn acquire() -> Option<Self> {
        Self::acquire_named(w!("Global\\Strata_SingleInstance_V2"), w!("Strata 叠境")).ok().flatten()
    }

    fn acquire_named(mutex: PCWSTR, window_title: PCWSTR) -> windows::core::Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(None, false, mutex)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                if let Ok(hwnd) = FindWindowW(None, window_title) {
                    if !hwnd.0.is_null() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                return Ok(None);
            }
            Ok(Some(Self { _handle: handle }))
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self._handle); }
    }
}

struct UiShared {
    device_group: Arc<device_group::DeviceGroup>,
    server: Arc<HostServer>,
    thumb_bytes: Mutex<Vec<u8>>,
    snapshot: Mutex<Option<HostRuntimeSnapshot>>,
    firewall_rule_ok: AtomicBool,
    ipv6_binding_disabled: AtomicBool,
    window_visible: AtomicBool,
}

impl UiShared {
    fn refresh_system_net_checks(&self) {
        self.firewall_rule_ok
            .store(probe_firewall_rule_ok(self.server.store.state().settings.media_port), Ordering::Relaxed);
        self.ipv6_binding_disabled
            .store(probe_ipv6_binding_disabled(), Ordering::Relaxed);
    }
    fn get_thumbnail_jpeg(&self) -> Vec<u8> {
        self.thumb_bytes.lock().unwrap().clone()
    }

    fn get_snapshot_json(&self) -> Vec<u8> {
        let cached = self.snapshot.lock().unwrap().clone();
        let mut snap = cached.unwrap_or_else(|| build_snapshot(self));
        // Background discovery is cached. Session state, identity labels, PIN, and committed settings are read live.
        let state = self.server.store.state();
        snap.pin = state.pin;
        snap.host_name = state.host_name;
        snap.device_code = state.device_code;
        snap.settings = state.settings;
        snap.paired_devices = state.paired_devices;
        snap.has_fixed_pin = snap.settings.fixed_pin_hash.is_some();
        snap.telemetry = self.server.store.telemetry();
        snap.network_health.stun_public_addr = self.server.live_stun_public_addr();
        snap.network_health.nat_type = self.server.live_nat_type();
        snap.network_health.upnp_public_addr = self.server.live_upnp_public_addr();
        let relay_addr = if snap.settings.turn_mode == "off" {
            None
        } else {
            self.server.live_turn_relay_addr()
        };
        // A cached discovery snapshot can outlive a TURN, PIN, hostname, or port change.
        let (group_code, group_worker) = qr_group_credentials(&self.device_group);
        if let Ok(mut payload) = serde_json::from_str::<PairingQrPayload>(&snap.qr_payload_json) {
            let qr_dirty = payload.turn_relay != relay_addr
                || payload.pin != snap.pin
                || payload.name != snap.host_name
                || payload.port != snap.settings.media_port
                || payload.device_code != snap.device_code
                || payload.group_code != group_code
                || payload.group_worker != group_worker;
            if qr_dirty {
                payload.turn_relay = relay_addr.clone();
                payload.pin = snap.pin.clone();
                payload.name = snap.host_name.clone();
                payload.port = snap.settings.media_port;
                payload.device_code = snap.device_code.clone();
                payload.group_code = group_code;
                payload.group_worker = group_worker;
                (snap.qr_payload_json, snap.qr_svg) = render_pairing_qr(&payload);
            }
        } else if snap.network_health.turn_relay_addr != relay_addr {
            snap.qr_payload_json.clear();
            snap.qr_svg.clear();
        }
        if let Some(addr) = &relay_addr {
            snap.network_health.ipv6_diagnostic =
                format!("自定义中继在线（{addr}）。请从外部网络试连确认中继路径可达。");
        }
        if let Some((route, _ts)) = self.server.live_verified_wan() {
            snap.network_health.wan_verification = lumadesk_net::state::WanVerification::Verified;
            snap.network_health.ipv6_diagnostic = format!("已通过真实外部连接验证（{route}）。");
        }
        snap.network_health.turn_transport = self.server.turn_mgr.active_transport().map(str::to_owned);
        snap.network_health.turn_relay_active = relay_addr.is_some();
        snap.network_health.turn_relay_addr = relay_addr;
        snap.network_health.tun_bypass_active = self.server.is_tun_bypass_active();
        snap.network_health.signaling_online = self.server.signaling_online.load(Ordering::Relaxed);
        serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec())
    }

    fn refresh_snapshot_now(&self) {
        let snap = build_snapshot(self);
        *self.snapshot.lock().unwrap() = Some(snap);
    }

    fn refresh_thumbnail_now(&self) {
        if let Ok((jpeg, _, _)) = capture_desktop_thumbnail_jpeg(480, 270, 74) {
            *self.thumb_bytes.lock().unwrap() = jpeg;
        }
    }
}

fn config_file_path() -> PathBuf {
    let target = default_appdata_dir().join("host_config.json");
    // Transparent migration from early portable exe-dir config if present
    if !target.exists() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(legacy) = exe.parent().map(|d| d.join("lumadesk_host_state.json")) {
                if legacy.exists() {
                    let _ = std::fs::copy(&legacy, &target);
                }
            }
        }
    }
    target
}

fn qr_group_credentials(group: &device_group::DeviceGroup) -> (Option<String>, Option<String>) {
    match group.qr_credentials() {
        Some((code, worker)) => (Some(code), worker),
        None => (None, None),
    }
}

fn render_pairing_qr(payload: &PairingQrPayload) -> (String, String) {
    let json = serde_json::to_string(payload).unwrap_or_default();
    let image = QrCode::new(json.as_bytes())
        .map(|code| {
            code.render::<svg::Color>()
                .quiet_zone(false)
                .min_dimensions(180, 180)
                .dark_color(svg::Color("#151922"))
                .light_color(svg::Color("#ffffff"))
                .build()
        })
        .unwrap_or_default();
    (json, image)
}

fn build_snapshot(shared: &UiShared) -> HostRuntimeSnapshot {
    let server = &shared.server;
    let st = server.store.state();
    let inv = collect_host_ip_inventory();
    let displays = enumerate_displays()
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.info)
        .collect();

    let mut all_ips = inv.lan_ipv4s.clone();
    all_ips.extend(inv.stable_ipv6s.clone());
    all_ips.extend(inv.mesh_ipv4s.clone());
    if let Some(stun_addr) = server.live_stun_public_addr() {
        if !all_ips.contains(&stun_addr) {
            all_ips.push(stun_addr);
        }
    }

    let identity_pub_b64 =
        base64::engine::general_purpose::STANDARD.encode(server.store.identity().public_bytes());

    let turn_relay_addr = server.live_turn_relay_addr();
    let (group_code, group_worker) = qr_group_credentials(&shared.device_group);
    let qr_payload = PairingQrPayload {
        v: PROTOCOL_VERSION,
        host_id: st.host_id.clone(),
        device_code: st.device_code.clone(),
        name: st.host_name.clone(),
        ips: all_ips,
        port: st.settings.media_port,
        pin: st.pin.clone(),
        identity_pub_b64,
        mac_addr: inv.primary_mac.clone(),
        turn_relay: turn_relay_addr.clone(),
        group_code,
        group_worker,
    };
    let (qr_payload_json, qr_svg) = render_pairing_qr(&qr_payload);

    let nv_caps = lumadesk_encode::nvenc_native::probe_native_nvenc_capabilities();
    let mut network_health = evaluate_network_health(
        &inv,
        server.bonjour_active.load(Ordering::Relaxed),
        detect_virtual_audio_sink(),
        server.live_stun_public_addr(),
        server.live_nat_type(),
        server.signaling_online.load(Ordering::Relaxed),
    );
    network_health.turn_transport = server.turn_mgr.active_transport().map(str::to_owned);
    network_health.turn_relay_active = turn_relay_addr.is_some();
    network_health.turn_relay_addr = turn_relay_addr;
    network_health.supports_hdr10 = nv_caps.supports_hdr10();
    network_health.supports_yuv444 = nv_caps.supports_yuv444();
    network_health.firewall_rule_ok = shared.firewall_rule_ok.load(Ordering::Relaxed);
    network_health.ipv6_binding_disabled = shared.ipv6_binding_disabled.load(Ordering::Relaxed);
    network_health.upnp_public_addr = server.live_upnp_public_addr();
    network_health.tun_bypass_active = server.is_tun_bypass_active();
    if let Some((route, _ts)) = server.live_verified_wan() {
        network_health.wan_verification = lumadesk_net::state::WanVerification::Verified;
        network_health.ipv6_diagnostic = format!("已通过真实外部连接验证（{route}）。");
    }

    let has_fixed_pin = st.settings.fixed_pin_hash.is_some();

    HostRuntimeSnapshot {
        host_id: st.host_id,
        device_code: st.device_code,
        host_name: st.host_name,
        identity_fingerprint: server.store.identity().fingerprint(),
        pin: st.pin,
        has_fixed_pin,
        lan_ips: inv.lan_ipv4s,
        ipv6_addrs: inv.stable_ipv6s,
        gpu_name: server.gpu_name.clone(),
        displays,
        settings: st.settings,
        paired_devices: st.paired_devices,
        telemetry: server.store.telemetry(),
        network_health,
        audit_recent: server.store.recent_audit(20),
        qr_payload_json,
        qr_svg,
    }
}

fn respond_custom_protocol(
    shared: &Arc<UiShared>,
    request: wry::http::Request<Vec<u8>>,
    responder: wry::RequestAsyncResponder,
) {
    // Offload all blocking, PowerShell, COM/WASAPI, or network IPC calls off the WebView2 STA thread.
    let is_async_req = (request.method() == wry::http::Method::GET
        && matches!(request.uri().path(), "/api/mic-status"))
        || (request.method() == wry::http::Method::POST
            && matches!(
                request.uri().path(),
                "/api/disconnect"
                    | "/api/net-self-test"
                    | "/api/turn-test"
                    | "/api/revoke"
                    | "/api/autostart"
                    | "/api/create-shortcut"
                    | "/api/export-diagnostics"
                    | "/api/toggle-privacy"
                    | "/api/toggle-input-pause"
                    | "/api/v5/diagnose"
                    | "/api/v5/group/remove-device"
            ));
    if is_async_req {
        let shared = shared.clone();
        std::thread::spawn(move || responder.respond(handle_custom_protocol(&shared, request)));
    } else {
        responder.respond(handle_custom_protocol(shared, request));
    }
}

fn group_response(result: Result<serde_json::Value>) -> wry::http::Response<Cow<'static, [u8]>> {
    let (status, body) = match result {
        Ok(body) => (200, body),
        Err(error) => (400, serde_json::json!({"error": error.to_string()})),
    };
    wry::http::Response::builder().status(status)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Cow::Owned(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn handle_custom_protocol(
    shared: &Arc<UiShared>,
    request: wry::http::Request<Vec<u8>>,
) -> wry::http::Response<Cow<'static, [u8]>> {
    let method = request.method().as_str();
    let path = request.uri().path();
    let body_str = String::from_utf8_lossy(request.body());

    let build_resp = |status: u16, ctype: &str, bytes: Vec<u8>| {
        wry::http::Response::builder()
            .status(status)
            .header("Content-Type", ctype)
            .header("Access-Control-Allow-Origin", "*")
            .header("Cache-Control", "no-store")
            .body(Cow::Owned(bytes))
            .unwrap()
    };

    if method == "GET" && path == "/api/thumbnail.jpg" {
        return build_resp(200, "image/jpeg", shared.get_thumbnail_jpeg());
    }
    if method == "GET" && path == "/api/brand-icon.png" {
        return build_resp(200, "image/png", BRAND_ICON_64_PNG.to_vec());
    }

    if path.starts_with("/api/v5/") {
        let origin = request.headers().get("origin").and_then(|value| value.to_str().ok());
        let local_origin = origin.is_none_or(|value| value == "http://lumadesk.localhost");
        let json_type = request.headers().get("content-type").and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/json"));
        if !local_origin || request.body().len() > 8192 {
            return group_response(Err(anyhow::anyhow!("无效的 v5 本地请求")));
        }
        return group_response(match (method, path) {
            ("GET", "/api/v5/status") => shared.device_group.v5_status(),
            ("POST", "/api/v5/diagnose") => shared.device_group.v5_diagnose(),
            ("POST", "/api/v5/group/remove-device") if json_type => shared.device_group.v5_remove_device(request.body()),
            _ => Err(anyhow::anyhow!("不支持的 v5 请求")),
        });
    }

    if let Some(action) = path.strip_prefix("/api/group/") {
        let valid_method = match action {
            "status" | "code" => method == "GET",
            _ => method == "POST",
        };
        let json_type = request.headers().get("content-type")
            .and_then(|value| value.to_str().ok()).is_some_and(|value| value.starts_with("application/json"));
        let origin = request.headers().get("origin").and_then(|value| value.to_str().ok());
        let local_origin = origin.is_none_or(|origin| matches!(origin, "http://lumadesk.localhost" | "https://strata-webrtc.localhost"));
        return group_response(if valid_method && local_origin && (method == "GET" || json_type) && request.body().len() <= 262_144 {
            shared.device_group.api(action, request.body())
        } else {
            Err(anyhow::anyhow!("无效设备组请求"))
        });
    }

    let server = &shared.server;
    match (method, path) {
        ("GET", "/") | ("GET", "") => {
            build_resp(200, "text/html; charset=utf-8", UI_HTML.as_bytes().to_vec())
        }
        ("GET", "/api/status") => {
            let json = shared.get_snapshot_json();
            build_resp(200, "application/json; charset=utf-8", json)
        }
        ("GET", "/api/settings") => {
            let settings = serde_json::to_vec(&server.store.settings()).unwrap_or_else(|_| b"null".to_vec());
            build_resp(200, "application/json; charset=utf-8", settings)
        }
        ("GET", "/api/mic-status") => {
            let preferred = server.store.state().settings.mic_target_device_id;
            let pref_opt = (!preferred.trim().is_empty()).then_some(preferred.as_str());
            let status = lumadesk_audio::mic_render::probe_virtual_mic_status(pref_opt);
            let body = serde_json::to_vec(&status).unwrap_or_else(|_| b"{}".to_vec());
            build_resp(200, "application/json; charset=utf-8", body)
        }
        ("POST", "/api/refresh-pin") => {
            let pin = server.store.refresh_pin();
            let s_bg = shared.clone();
            std::thread::spawn(move || s_bg.refresh_snapshot_now());
            let json = serde_json::json!({ "pin": pin }).to_string();
            build_resp(200, "application/json; charset=utf-8", json.into_bytes())
        }
        ("POST", "/api/fixed-pin") => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_str) {
                if let Some(pin) = v.get("pin").and_then(|x| x.as_str()) {
                    if pin.trim().len() >= 4 {
                        server.store.set_fixed_pin(pin);
                        let s_bg = shared.clone();
                        std::thread::spawn(move || s_bg.refresh_snapshot_now());
                        return build_resp(
                            200,
                            "application/json; charset=utf-8",
                            b"{\"ok\":true}".to_vec(),
                        );
                    }
                }
            }
            build_resp(
                400,
                "application/json; charset=utf-8",
                b"{\"ok\":false,\"error\":\"pin too short\"}".to_vec(),
            )
        }
        ("POST", "/api/settings") => {
            let Ok(patch) = serde_json::from_str(&body_str) else {
                return build_resp(400, "application/json; charset=utf-8", b"{\"ok\":false}".to_vec());
            };
            match server.store.save_settings_patch(patch) {
              Ok((prev, settings)) => {
                if prev.privacy_mode != settings.privacy_mode {
                    if settings.privacy_mode == "off" {
                        lumadesk_net::privacy::disable_privacy_curtain();
                    } else if server.store.telemetry().connected {
                        lumadesk_net::privacy::apply_privacy_mode(&settings.privacy_mode);
                    }
                }
                if prev.host_mute_enabled != settings.host_mute_enabled
                    && server.store.telemetry().connected
                {
                    if settings.host_mute_enabled {
                        if let Err(error) = lumadesk_audio::mute::enable_host_mute() {
                            lumadesk_audio::mute::restore_original_audio_endpoint();
                            let mut current = server.store.settings();
                            current.host_mute_enabled = false;
                            server.store.update_settings(current);
                            server.report_host_mute_failure(error.to_string());
                        }
                    } else {
                        lumadesk_audio::mute::restore_original_audio_endpoint();
                    }
                }
                if prev.upnp_enabled != settings.upnp_enabled {
                    if !settings.upnp_enabled {
                        *server.upnp_public_addr.lock().unwrap() = None;
                    }
                    lumadesk_net::upnp::notify_upnp_setting_changed();
                }
                if (prev.mic_passthrough && !settings.mic_passthrough)
                    || (prev.mic_auto_default && !settings.mic_auto_default)
                {
                    std::thread::spawn(|| {
                        lumadesk_audio::mute::restore_original_mic_endpoint();
                    });
                }
                let s_bg = shared.clone();
                std::thread::spawn(move || s_bg.refresh_snapshot_now());
                server.notify_host_state_changed();
                build_resp(200, "application/json; charset=utf-8", b"{\"ok\":true}".to_vec())
              }
              Err(err) => {
                warn!("Host settings save failed: {err:#}");
                build_resp(500, "application/json; charset=utf-8", b"{\"ok\":false}".to_vec())
              }
            }
        }
        ("POST", "/api/hostname") => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_str) {
                if let Some(name) = v.get("host_name").and_then(|x| x.as_str()) {
                    server.store.set_host_name(name.to_string());
                    let s_bg = shared.clone();
                    std::thread::spawn(move || s_bg.refresh_snapshot_now());
                }
            }
            build_resp(
                200,
                "application/json; charset=utf-8",
                b"{\"ok\":true}".to_vec(),
            )
        }
        ("POST", "/api/revoke") => {
            let request = serde_json::from_str::<serde_json::Value>(&body_str).ok();
            let id = request
                .as_ref()
                .and_then(|value| value.get("client_id"))
                .and_then(|value| value.as_str())
                .filter(|id| !id.trim().is_empty());
            let (status, message) = match id {
                None => (400, "缺少要移除的设备"),
                Some(id) => match server.revoke_device_and_confirm(id, Duration::from_secs(4)) {
                    Ok(()) => (200, "已移除设备授权"),
                    Err(RevokeDeviceError::Unavailable) => (503, "宿主未确认撤销，请重试"),
                    Err(RevokeDeviceError::TimedOut) => {
                        (504, "等待宿主确认撤销超时，请刷新设备列表核对")
                    }
                    Err(RevokeDeviceError::SaveFailed(error)) => {
                        warn!("Could not persist device revocation: {error:#}");
                        (500, "未能保存设备撤销，请重试")
                    }
                },
            };
            let revoked = status == 200;
            let body = serde_json::json!({"ok": revoked, "revoked": revoked, "message": message});
            build_resp(status, "application/json; charset=utf-8", body.to_string().into_bytes())
        }
        ("POST", "/api/disconnect") => {
            let (status, body) = match server.disconnect_and_confirm(Duration::from_secs(4)) {
                Ok(()) => {
                    if server.store.telemetry().connected {
                        (409, serde_json::json!({"ok": false, "message": "宿主仍报告有远程连接，请核对后重试"}))
                    } else {
                        (200, serde_json::json!({"ok": true, "disconnected": true}))
                    }
                }
                Err(DisconnectError::Unavailable) => (503, serde_json::json!({"ok": false, "message": "无法请求宿主断开，请重试"})),
                Err(DisconnectError::TimedOut) => (504, serde_json::json!({"ok": false, "message": "等待宿主确认断开超时，请核对连接状态后重试"})),
            };
            build_resp(status, "application/json; charset=utf-8", body.to_string().into_bytes())
        }
        ("POST", "/api/toggle-privacy") => {
            let mut st = server.store.state().settings;
            if st.privacy_mode == "off" {
                st.privacy_mode = "black".to_string();
                lumadesk_net::privacy::apply_privacy_mode("black");
            } else {
                st.privacy_mode = "off".to_string();
                lumadesk_net::privacy::disable_privacy_curtain();
            }
            let next_mode = st.privacy_mode.clone();
            server.store.update_settings(st);
            server.notify_host_state_changed();
            shared.refresh_snapshot_now();
            let body = serde_json::json!({ "ok": true, "privacy_mode": next_mode }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/toggle-input-pause") => {
            let mut st = server.store.state().settings;
            st.allow_input_control = !st.allow_input_control;
            let allow = st.allow_input_control;
            server.store.update_settings(st);
            server.notify_host_state_changed();
            shared.refresh_snapshot_now();
            let body = serde_json::json!({ "ok": true, "allow_input_control": allow }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/open-url") => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_str) {
                if let Some(url) = v.get("url").and_then(|x| x.as_str()) {
                    if url.starts_with("https://dash.cloudflare.com")
                        || url.starts_with("https://github.com/suuk324/Strata")
                        || url.starts_with("https://vb-audio.com/Cable")
                    {
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        let _ = std::process::Command::new("rundll32")
                            .creation_flags(CREATE_NO_WINDOW)
                            .args(["url.dll,FileProtocolHandler", url])
                            .spawn();
                    }
                }
            }
            build_resp(
                200,
                "application/json; charset=utf-8",
                b"{\"ok\":true}".to_vec(),
            )
        }
        ("POST", "/api/open-save-dir") => {
            let dir = server.store.state().settings.file_save_dir;
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
            build_resp(
                200,
                "application/json; charset=utf-8",
                b"{\"ok\":true}".to_vec(),
            )
        }
        ("POST", "/api/export-diagnostics") => {
            let inv = collect_host_ip_inventory();
            let health = evaluate_network_health(
                &inv,
                server.bonjour_active.load(Ordering::Relaxed),
                detect_virtual_audio_sink(),
                server.live_stun_public_addr(),
                server.live_nat_type(),
                server.signaling_online.load(Ordering::Relaxed),
            );
            let json = server.store.export_sanitized_diagnostics(&health);
            let dir = PathBuf::from(&server.store.state().settings.file_save_dir);
            let _ = std::fs::create_dir_all(&dir);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let file = dir.join(format!("strata_diagnostics_{ts}.json"));
            let msg = match std::fs::write(&file, json) {
                Ok(_) => {
                    let _ = std::process::Command::new("explorer")
                        .args(["/select,", &file.to_string_lossy()])
                        .spawn();
                    format!("已导出脱敏诊断包至 {}", file.display())
                }
                Err(e) => format!("导出诊断包失败: {e}"),
            };
            let body = serde_json::json!({ "ok": true, "message": msg }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/firewall") => {
            let srv_fw = server.clone();
            let s_bg = shared.clone();
            std::thread::spawn(move || {
                let msg = configure_windows_firewall(&srv_fw);
                info!("Firewall action completed: {msg}");
                s_bg.refresh_system_net_checks();
                s_bg.refresh_snapshot_now();
            });
            let body = serde_json::json!({
                "message": "请确认管理员权限，放行当前 Strata 程序及 UDP 媒体端口。"
            })
            .to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/network-init") => {
            let srv_init = server.clone();
            let s_bg = shared.clone();
            std::thread::spawn(move || {
                let msg = run_one_click_network_init(&srv_init);
                info!("One-click network init completed: {msg}");
                std::thread::sleep(Duration::from_millis(1600));
                s_bg.refresh_system_net_checks();
                s_bg.refresh_snapshot_now();
            });
            let body = serde_json::json!({
                "ok": true,
                "message": "已弹出管理员确认窗口，同意后将一次性永久开启 IPv6 并放行防火墙（重启电脑后同样永久生效）！"
            })
            .to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/enable-ipv6") => {
            let s_bg = shared.clone();
            std::thread::spawn(move || {
                enable_windows_ipv6_binding();
                std::thread::sleep(Duration::from_secs(2));
                s_bg.refresh_system_net_checks();
                s_bg.refresh_snapshot_now();
            });
            let body = serde_json::json!({
                "message": "已弹出管理员授权窗口，确认后将开启物理网卡 IPv6 并自动刷新状态！"
            })
            .to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/autostart") => {
            let enabled = serde_json::from_str::<serde_json::Value>(&body_str)
                .ok()
                .and_then(|v| v.get("enabled").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            let ok = set_windows_autostart(enabled);
            let mut st = server.store.state().settings;
            st.auto_start = enabled && ok;
            server.store.update_settings(st);
            let s_bg = shared.clone();
            std::thread::spawn(move || s_bg.refresh_snapshot_now());
            let msg = if ok {
                if enabled { "已开启开机自动启动" } else { "已关闭开机自动启动" }
            } else {
                "设置开机自启失败"
            };
            let body = serde_json::json!({ "ok": ok, "message": msg }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/create-shortcut") => {
            let ok = create_desktop_shortcut();
            let msg = if ok {
                "已在桌面创建「Strata 叠境」快捷方式"
            } else {
                "创建桌面快捷方式失败"
            };
            let body = serde_json::json!({ "ok": ok, "message": msg }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/service-action") => {
            let action = serde_json::from_str::<serde_json::Value>(&body_str)
                .ok()
                .and_then(|v| v.get("action").and_then(|s| s.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "install".to_string());
            let msg = trigger_system_service_action(&action);
            let body = serde_json::json!({ "ok": true, "message": msg }).to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/turn-config") => {
            let (status, ok, message) = match serde_json::from_str::<lumadesk_net::state::TurnConfigPatch>(&body_str) {
                Ok(patch) if matches!(patch.turn_mode.as_str(), "off" | "cloudflare" | "custom" | "auto") => {
                    let enabled = patch.turn_mode != "off";
                    match server.store.save_turn_config(patch) {
                        Ok(()) => {
                            server.turn_mgr.set_enabled(enabled);
                            let s_bg = shared.clone();
                            std::thread::spawn(move || s_bg.refresh_snapshot_now());
                            let message = if enabled {
                                "中继配置已保存，将在直连不可用时作为兜底"
                            } else {
                                "中继已关闭，直连可继续使用"
                            };
                            (200, true, message)
                        }
                        Err(error) => {
                            warn!("Could not save TURN settings: {error:#}");
                            (500, false, "中继配置未保存，请重试")
                        }
                    }
                }
                _ => (400, false, "中继配置格式无效"),
            };
            let body = serde_json::json!({ "ok": ok, "message": message }).to_string();
            build_resp(status, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/turn-test") => {
            // Allow testing unsaved form inputs directly OR saved DPAPI credentials
            let saved_spec = server.store.resolved_turn_spec();
            let test_spec = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_str) {
                let mode = v.get("turn_mode").and_then(|x| x.as_str()).unwrap_or("");
                match mode {
                    "cloudflare" => {
                        let key_id = v
                            .get("cf_turn_key_id")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let input_tok = v
                            .get("cf_api_token")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let tok = if !input_tok.is_empty() {
                            input_tok
                        } else if let lumadesk_net::turn::TurnProviderSpec::Cloudflare {
                            api_token,
                            ..
                        } = saved_spec
                        {
                            api_token
                        } else {
                            String::new()
                        };
                        lumadesk_net::turn::TurnProviderSpec::Cloudflare {
                            key_id,
                            api_token: tok,
                        }
                    }
                    "custom" => {
                        let turn_url = v
                            .get("turn_server_url")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let username = v
                            .get("turn_username")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let input_cred = v
                            .get("turn_credential")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let cred = if !input_cred.is_empty() {
                            input_cred
                        } else if let lumadesk_net::turn::TurnProviderSpec::Custom {
                            credential,
                            ..
                        } = saved_spec
                        {
                            credential
                        } else {
                            String::new()
                        };
                        lumadesk_net::turn::TurnProviderSpec::Custom {
                            turn_url,
                            username,
                            credential: cred,
                        }
                    }
                    "off" => lumadesk_net::turn::TurnProviderSpec::Off,
                    _ => saved_spec,
                }
            } else {
                saved_spec
            };

            let res = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match rt {
                    Ok(r) => r.block_on(lumadesk_net::turn::test_turn_connectivity(test_spec)),
                    Err(e) => lumadesk_net::turn::TurnTestResult {
                        ok: false,
                        mode: "error".to_string(),
                        server_addr: None,
                        relayed_addr: None,
                        rtt_ms: None,
                        message: format!("创建异步运行时失败: {e}"),
                    },
                }
            })
            .join()
            .unwrap_or_else(|_| lumadesk_net::turn::TurnTestResult {
                ok: false,
                mode: "error".to_string(),
                server_addr: None,
                relayed_addr: None,
                rtt_ms: None,
                message: "中继测试线程异常退出".to_string(),
            });

            let body = serde_json::to_vec(&res).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
            build_resp(200, "application/json; charset=utf-8", body)
        }
        ("POST", "/api/net-self-test") => {
            // This endpoint already runs off the UI thread in respond_custom_protocol.
            let (status, snapshot) = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => match runtime.block_on(server.connectivity_self_test_snapshot()) {
                    Ok(snapshot) => (200, snapshot),
                    Err(ConnectivitySelfTestError::NetworkUnavailable) => (
                        503,
                        serde_json::json!({"ok": false, "error": "宿主网络尚未就绪，请稍后重试"}),
                    ),
                    Err(ConnectivitySelfTestError::ProbeTimedOut) => (
                        504,
                        serde_json::json!({"ok": false, "error": "未等到本轮探测结果，请检查网络后重试"}),
                    ),
                },
                Err(error) => {
                    warn!("Could not start network self-test: {error}");
                    (500, serde_json::json!({"ok": false, "error": "宿主无法启动自检，请重试"}))
                }
            };
            build_resp(status, "application/json; charset=utf-8", snapshot.to_string().into_bytes())
        }
        _ => build_resp(404, "text/plain", b"Not Found".to_vec()),
    }
}

fn firewall_program_literal() -> Option<String> {
    Some(std::env::current_exe().ok()?.to_str()?.replace('\'', "''"))
}

fn probe_firewall_rule_ok(port: u16) -> bool {
    use std::os::windows::process::CommandExt;
    let Some(program) = firewall_program_literal() else { return false; };
    let script = format!(r#"
$ErrorActionPreference = 'Stop'
$policy = New-Object -ComObject HNetCfg.FwPolicy2
$programIn = 0
$programOut = 0
$media = 0
foreach ($rule in $policy.Rules) {{
    if (-not $rule.Enabled -or $rule.Action -ne 1) {{ continue }}
    $path = [Environment]::ExpandEnvironmentVariables([string]$rule.ApplicationName)
    if ($path -eq '{program}' -and $rule.Protocol -eq 256) {{
        if ($rule.Direction -eq 1) {{ $programIn = $programIn -bor $rule.Profiles }}
        if ($rule.Direction -eq 2) {{ $programOut = $programOut -bor $rule.Profiles }}
    }}
    if (!$path -and !$rule.ServiceName -and $rule.Direction -eq 1 -and $rule.Protocol -eq 17 -and
        ($rule.LocalPorts -split ',\s*') -contains '{port}') {{
        $media = $media -bor $rule.Profiles
    }}
}}
# NET_FW_PROFILE2_DOMAIN | NET_FW_PROFILE2_PRIVATE | NET_FW_PROFILE2_PUBLIC.
if (($programIn -band $programOut -band $media -band 7) -ne 7) {{ exit 1 }}
"#);
    std::process::Command::new("powershell.exe")
        .creation_flags(0x0800_0000)
        .args(["-NoProfile", "-EncodedCommand", &encode_powershell_utf16_b64(&script)])
        .status()
        .is_ok_and(|status| status.success())
}

fn firewall_setup_script(port: u16) -> Option<String> {
    let program = firewall_program_literal()?;
    Some(format!(r#"
$ErrorActionPreference = 'Stop'
foreach ($direction in 'Inbound','Outbound') {{
    $name = "Strata-Program-$direction"
    $rule = Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
    if ($rule) {{
        $rule | Set-NetFirewallRule -Enabled True -Profile Any -Action Allow -Direction $direction -Program '{program}'
    }} else {{
        New-NetFirewallRule -Name $name -DisplayName "Strata program ($direction)" -Profile Any -Direction $direction -Action Allow -Program '{program}' | Out-Null
    }}
}}
$ports = @('5353','47988','{port}' | Select-Object -Unique)
$name = 'Strata-Media-UDP'
$rule = Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
if ($rule) {{
    $rule | Set-NetFirewallRule -Enabled True -Profile Any -Action Allow -Direction Inbound -Protocol UDP -LocalPort $ports
}} else {{
    New-NetFirewallRule -Name $name -DisplayName 'Strata media and discovery (UDP)' -Profile Any -Direction Inbound -Action Allow -Protocol UDP -LocalPort $ports | Out-Null
}}
"#))
}

fn encode_powershell_utf16_b64(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

fn run_elevated_powershell_script(script: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let encoded = encode_powershell_utf16_b64(script);
    let launcher = format!(
        "try {{ $child = Start-Process powershell.exe -Verb RunAs -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand','{encoded}' -Wait -PassThru -ErrorAction Stop; exit $child.ExitCode }} catch {{ exit 1 }}"
    );
    std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", &launcher])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn probe_ipv6_binding_disabled() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = "$a = Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object {$_.Status -eq 'Up' -and ($_.MediaType -match '802' -or $_.NdisPhysicalMedium -in @(1,9,14))}; \
                  if ($a) { $d = $a | Get-NetAdapterBinding -ComponentID ms_tcpip6 -ErrorAction SilentlyContinue | Where-Object {-not $_.Enabled}; \
                  if ($d) { 'DISABLED' } else { 'OK' } } else { 'OK' }";
    let encoded = encode_powershell_utf16_b64(script);
    std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-EncodedCommand", &encoded])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "DISABLED")
        .unwrap_or(false)
}

fn run_one_click_network_init(server: &HostServer) -> String {
    let port = server.store.state().settings.media_port;
    let Some(firewall) = firewall_setup_script(port) else {
        return "无法读取当前 Strata 程序路径".into();
    };
    let script = format!(
        "Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object {{$_.MediaType -match '802' -or $_.NdisPhysicalMedium -in @(1,9,14)}} | ForEach-Object {{ Enable-NetAdapterBinding -Name $_.Name -ComponentID ms_tcpip6 -ErrorAction SilentlyContinue }}; {firewall}"
    );
    if run_elevated_powershell_script(&script) {
        format!("已永久启用 IPv6 并放行 UDP 5353,47988,{port}")
    } else {
        "管理员初始化取消或失败".to_string()
    }
}

fn enable_windows_ipv6_binding() {
    let script = "Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object {$_.MediaType -match '802' -or $_.NdisPhysicalMedium -in @(1,9,14)} | ForEach-Object { Enable-NetAdapterBinding -Name $_.Name -ComponentID ms_tcpip6 -ErrorAction SilentlyContinue }";
    let _ = run_elevated_powershell_script(script);
}

fn set_windows_autostart(enabled: bool) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else { return false; };
    let exe_str = exe.to_string_lossy().replace('\'', "''");
    let cmd = if enabled {
        format!(
            "Set-ItemProperty -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run' -Name 'Strata' -Value '\"{exe_str}\"'"
        )
    } else {
        "Remove-ItemProperty -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run' -Name 'Strata' -ErrorAction SilentlyContinue".to_string()
    };
    std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", &cmd])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn create_desktop_shortcut() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else { return false; };
    let exe_str = exe.to_string_lossy().replace('\'', "''");
    let work_dir = exe
        .parent()
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $lnk = $ws.CreateShortcut([Environment]::GetFolderPath('Desktop') + '\\Strata 叠境.lnk'); \
         $lnk.TargetPath = '{exe_str}'; \
         $lnk.WorkingDirectory = '{work_dir}'; \
         $lnk.IconLocation = '{exe_str},0'; \
         $lnk.Description = 'Strata 叠境远程桌面'; \
         $lnk.Save()"
    );
    std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", &script])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn trigger_system_service_action(action: &str) -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let flag = if action == "uninstall" { "--uninstall" } else { "--install" };
    let svc_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lumadesk-svc.exe")));
    let Some(svc_path) = svc_exe.filter(|p| p.exists()) else {
        return "当前为绿色单文件模式，需将 lumadesk-svc.exe 置于同目录后才可安装锁屏/UAC 系统服务。".to_string();
    };
    let path_str = svc_path.to_string_lossy().replace('\'', "''");
    std::thread::spawn(move || {
        let _ = std::process::Command::new("powershell")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-NoProfile",
                "-Command",
                &format!("Start-Process -FilePath '{path_str}' -ArgumentList '{flag}' -Verb RunAs -Wait"),
            ])
            .status();
    });
    if action == "uninstall" {
        "已弹出管理员授权窗口，确认后将卸载后台系统服务。".to_string()
    } else {
        "已弹出管理员授权窗口，确认后将安装锁屏与 UAC 远程支持服务。".to_string()
    }
}

fn configure_windows_firewall(server: &HostServer) -> String {
    let port = server.store.state().settings.media_port;
    let Some(script) = firewall_setup_script(port) else {
        return "无法读取当前 Strata 程序路径".into();
    };
    if run_elevated_powershell_script(&script) && probe_firewall_rule_ok(port) {
        format!("已放行当前 Strata 程序及 UDP {port}。")
    } else {
        format!("防火墙授权取消或失败，请检查当前程序及 UDP {port} 的规则。")
    }
}

/// Loads the supersampled 32x32 RGBA Strata optical-glass icon for the Windows system tray & taskbar.
fn build_brand_rgba_icon() -> (Vec<u8>, u32, u32) {
    (TRAY_ICON_32_RGBA.to_vec(), 32, 32)
}

#[derive(Debug, Clone)]
enum AppEvent {
    Ipc(String),
    TrayShow,
    TrayCopyCode,
    TrayRefreshPin,
    TrayDisconnect,
    TrayDisconnectFinished { confirmed: bool },
    TrayQuit,
    SyncSessionStatus,
}

fn tray_session_text(
    connected: bool,
    disconnect_pending: bool,
    disconnect_failed: bool,
) -> (&'static str, &'static str) {
    if disconnect_pending {
        ("Strata 叠境 — 正在等待宿主确认断开", "正在断开远程连接…")
    } else if connected && disconnect_failed {
        ("Strata 叠境 — 断开未确认，仍在被控", "断开未确认 · 重试断开")
    } else if connected {
        ("Strata 叠境 — 正在被控，可右键断开", "断开当前远程连接")
    } else {
        ("Strata 叠境 — 等待连接", "断开当前远程连接")
    }
}

fn init_logging_and_panic_hook() {
    let rolling = RollingLogWriter::new(default_logs_dir(), "strata.log");
    let writer_clone = rolling.clone();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_writer(move || writer_clone.clone())
        .try_init();

    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error!("PANIC HOOK triggered (emergency safe cleanup): {info}");
        lumadesk_net::privacy::disable_privacy_curtain();
        lumadesk_audio::mute::restore_original_audio_endpoint();
        lumadesk_audio::mute::restore_original_mic_endpoint();
        prev(info);
    }));
    // On startup, recover original physical audio & mic devices on a background thread
    // so main thread COM apartment remains strictly STA for tao/WebView2.
    std::thread::spawn(|| {
        lumadesk_audio::mute::restore_original_audio_endpoint();
        lumadesk_audio::mute::restore_original_mic_endpoint();
    });
}

fn show_error_dialog(message: &str) {
    let title: Vec<u16> = "Strata 叠境 — 启动失败\0".encode_utf16().collect();
    let body: Vec<u16> = format!("{message}\0").encode_utf16().collect();
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn webview_data_dir(subdir: &str) -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Strata").join("WebView2"))
        .unwrap_or_else(|_| default_appdata_dir().join("WebView2"));
    let dir = base.join(subdir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

mod controller;
mod device_group;
mod group_capture;
mod group_session;

fn main() {
    if std::env::args_os().any(|arg| arg == "--controller") {
        if let Err(error) = controller::run() {
            show_error_dialog(&format!("无法启动 Strata 主控：{error:#}"));
            std::process::exit(1);
        }
        return;
    }
    let headless = std::env::args().any(|a| a == "--headless");
    if let Err(e) = run_app(headless) {
        error!("Strata Host fatal startup error: {e:#}");
        if headless {
            eprintln!("Error: {e:#}");
        } else {
            show_error_dialog(&format!(
                "程序启动遇到问题：\n\n{e:#}\n\n请确认系统已安装 Microsoft Edge WebView2 Runtime。\n详细日志：%APPDATA%\\Strata\\logs\\strata.log"
            ));
        }
        std::process::exit(1);
    }
}

fn run_app(headless: bool) -> Result<()> {
    lumadesk_capture::ensure_dpi_aware();
    init_logging_and_panic_hook();

    let _instance_guard = if !headless {
        match SingleInstanceGuard::acquire() {
            Some(g) => Some(g),
            None => {
                info!("Another LumaDesk Host instance is already running; brought to foreground.");
                return Ok(());
            }
        }
    } else {
        None
    };

    let store = HostStateStore::load_or_create(config_file_path());
    let server = Arc::new(HostServer::new(store));

    let shared = Arc::new(UiShared {
        device_group: device_group::DeviceGroup::new(server.clone()),
        server: server.clone(),
        thumb_bytes: Mutex::new(Vec::new()),
        snapshot: Mutex::new(None),
        firewall_rule_ok: AtomicBool::new(false),
        ipv6_binding_disabled: AtomicBool::new(false),
        window_visible: AtomicBool::new(!headless),
    });

    if let Err(error) = shared.device_group.ensure_default_group() {
        warn!("Failed to auto-initialize personal device group: {error:#}");
    }

    // Dedicated background thread for snapshot & desktop thumbnail refresh.
    // NEVER run DXGI/WGC/SetThreadDesktop on the GUI STA thread!
    // Automatically pauses when the main window is hidden in the system tray (0 idle CPU/GPU).
    {
        let shared_bg = shared.clone();
        std::thread::Builder::new()
            .name("lumadesk-ui-cache".into())
            .spawn(move || {
                shared_bg.refresh_thumbnail_now();
                shared_bg.refresh_snapshot_now();
                shared_bg.refresh_system_net_checks();
                shared_bg.refresh_snapshot_now();
                let mut tick: u64 = 0;
                loop {
                    std::thread::sleep(Duration::from_millis(1200));
                    if !shared_bg.window_visible.load(Ordering::Relaxed) {
                        continue;
                    }
                    shared_bg.refresh_snapshot_now();
                    tick = tick.wrapping_add(1);
                    if tick % 4 == 0 {
                        shared_bg.refresh_thumbnail_now();
                    }
                }
            })
            .ok();
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("初始化 Tokio 异步运行时失败")?;

    rt.spawn(shared.device_group.clone().run());
    rt.spawn(shared.device_group.clone().run_v5_lan());
    rt.spawn(shared.device_group.clone().run_v5_assist());

    let srv_bg = server.clone();
    rt.spawn(async move {
        if let Err(e) = srv_bg.run().await {
            error!("HostServer terminated: {e:#}");
        }
    });

    if headless {
        let snap = build_snapshot(&shared);
        info!(
            "Running in --headless mode. Code={} | UDP :{} | LAN={:?} | ID={}",
            snap.device_code,
            snap.settings.media_port,
            snap.lan_ips,
            snap.identity_fingerprint
        );
        rt.block_on(tokio::signal::ctrl_c())?;
        server.graceful_shutdown();
        return Ok(());
    }

    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::windows::WindowExtWindows;
    use tao::window::{Icon as WinIcon, WindowBuilder};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon as TrayIconImg, MouseButton, TrayIconBuilder, TrayIconEvent};
    use wry::{WebContext, WebViewBuilder};

    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let (rgba, iw, ih) = build_brand_rgba_icon();
    let win_icon = WinIcon::from_rgba(rgba.clone(), iw, ih).ok();
    let tray_img = TrayIconImg::from_rgba(rgba, iw, ih).context("构建系统托盘图标失败")?;

    let tray_menu = Menu::new();
    let item_show = MenuItem::new("打开 Strata 叠境", true, None);
    let item_copy = MenuItem::new("复制本机 9 位设备码", true, None);
    let item_pin = MenuItem::new("刷新安全验证码", true, None);
    let item_disc = MenuItem::new("断开当前远程连接", false, None);
    let item_quit = MenuItem::new("退出 Strata 叠境", true, None);
    let id_show = item_show.id().clone();
    let id_copy = item_copy.id().clone();
    let id_pin = item_pin.id().clone();
    let id_disc = item_disc.id().clone();
    let id_quit = item_quit.id().clone();
    let _ = tray_menu.append(&item_show);
    let _ = tray_menu.append(&item_copy);
    let _ = tray_menu.append(&item_pin);
    let _ = tray_menu.append(&item_disc);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_quit);

    let tray_icon = match TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("Strata 叠境 — 等待连接")
        .with_icon(tray_img)
        .build()
    {
        Ok(t) => Some(t),
        Err(e) => {
            warn!("TrayIconBuilder failed (continuing without tray icon): {e}");
            None
        }
    };
    let has_tray = tray_icon.is_some();

    let proxy_menu = proxy.clone();
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        if ev.id == id_show {
            let _ = proxy_menu.send_event(AppEvent::TrayShow);
        } else if ev.id == id_copy {
            let _ = proxy_menu.send_event(AppEvent::TrayCopyCode);
        } else if ev.id == id_pin {
            let _ = proxy_menu.send_event(AppEvent::TrayRefreshPin);
        } else if ev.id == id_disc {
            let _ = proxy_menu.send_event(AppEvent::TrayDisconnect);
        } else if ev.id == id_quit {
            let _ = proxy_menu.send_event(AppEvent::TrayQuit);
        }
    }));

    let proxy_tray = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
        if let TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } = ev
        {
            let _ = proxy_tray.send_event(AppEvent::TrayShow);
        }
    }));

    // Main frameless desktop window served via zero-port custom protocol
    let main_window = WindowBuilder::new()
        .with_title("Strata 叠境")
        .with_decorations(false)
        .with_window_icon(win_icon)
        .with_inner_size(LogicalSize::new(1080.0, 700.0))
        .with_min_inner_size(LogicalSize::new(880.0, 580.0))
        .build(&event_loop)
        .context("创建主窗口失败")?;

    unsafe {
        let hwnd = HWND(main_window.hwnd() as *mut core::ffi::c_void);
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }

    info!(
        "Main window created: scale_factor={:.2}, physical_inner={:?}",
        main_window.scale_factor(),
        main_window.inner_size()
    );

    let mut main_web_ctx = WebContext::new(Some(webview_data_dir("main")));
    let proxy_ipc = proxy.clone();
    let shared_main = shared.clone();
    let main_webview = WebViewBuilder::with_web_context(&mut main_web_ctx)
        .with_asynchronous_custom_protocol("lumadesk".into(), move |_id, req, responder| {
            respond_custom_protocol(&shared_main, req, responder);
        })
        .with_url("lumadesk://localhost/")
        .with_clipboard(true)
        .with_focused(true)
        .with_ipc_handler(move |req| {
            let _ = proxy_ipc.send_event(AppEvent::Ipc(req.body().to_string()));
        })
        .build(&main_window)
        .context("初始化主界面 WebView2 失败")?;

    // Never spawn a floating overlay/pill window on the Windows desktop during remote sessions.
    // Connection state and one-click disconnect remain available in the system tray and main window.

    info!("LumaDesk Desktop GUI initialized and visible.");

    // Keep the local indicator and tray actions synchronized with the live session.
    {
        let srv_watch = server.clone();
        let proxy_watch = proxy.clone();
        rt.spawn(async move {
            let mut last_vis = false;
            loop {
                tokio::time::sleep(Duration::from_millis(600)).await;
                let cur = srv_watch.store.telemetry().connected;
                if cur != last_vis {
                    last_vis = cur;
                    let _ = proxy_watch.send_event(AppEvent::SyncSessionStatus);
                }
            }
        });
    }

    let main_id = main_window.id();
    let srv_ev = server.clone();
    let shared_ev = shared.clone();
    let mut tray_disconnect_pending = false;
    let mut group_windows: std::collections::HashMap<_, controller::GroupViewer> = std::collections::HashMap::new();

    event_loop.run(move |event, event_target, control_flow| {
        let _ = (&tray_icon, &main_webview, &_instance_guard);
        *control_flow = ControlFlow::Wait;
        let set_host_visible = |visible: bool| {
            let was_visible = shared_ev.window_visible.swap(visible, Ordering::Relaxed);
            if visible {
                main_window.set_visible(true);
                main_window.set_minimized(false);
                main_window.set_focus();
                if !was_visible {
                    let s_bg = shared_ev.clone();
                    std::thread::spawn(move || {
                        s_bg.refresh_thumbnail_now();
                        s_bg.refresh_snapshot_now();
                    });
                }
                let _ = main_webview.evaluate_script(
                    "window.__strataSetVisible && window.__strataSetVisible(true);",
                );
            } else {
                main_window.set_visible(false);
                let _ = main_webview.evaluate_script(
                    "window.__strataSetVisible && window.__strataSetVisible(false);",
                );
            }
        };
        let update_tray = |connected, pending, failed| {
            let (tip, label) = tray_session_text(connected, pending, failed);
            item_disc.set_text(label);
            item_disc.set_enabled(connected && !pending);
            if let Some(ref icon) = tray_icon {
                if let Err(e) = icon.set_tooltip(Some(tip)) {
                    warn!("Could not update Strata tray status: {e}");
                }
            }
        };
        match event {
            Event::WindowEvent { window_id, event: WindowEvent::CloseRequested, .. }
                if group_windows.contains_key(&window_id) => {
                    if let Some(view) = group_windows.remove(&window_id) {
                        view.close();
                    }
                }
            Event::UserEvent(ev) => match ev {
                AppEvent::Ipc(cmd) => match cmd.as_str() {
                    "drag" => {
                        let _ = main_window.drag_window();
                    }
                    "minimize" => main_window.set_minimized(true),
                    "maximize" => main_window.set_maximized(!main_window.is_maximized()),
                    "show_main" => {
                        set_host_visible(true);
                    }
                    group if group.starts_with("open_group_controller:") => {
                        let session = group.trim_start_matches("open_group_controller:");
                        if session.len() == 32 && session.bytes().all(|value| value.is_ascii_hexdigit()) {
                            match controller::open_group_viewer(event_target, shared_ev.device_group.clone(), session) {
                                Ok(view) => { group_windows.insert(view.window.id(), view); }
                                Err(error) => show_error_dialog(&format!("无法启动 WebRTC 主控：{error:#}")),
                            }
                        }
                    }
                    "controller_devices" => {
                        if let Ok(devices) = controller::saved_devices() {
                            if let Ok(json) = serde_json::to_string(&devices) {
                                let _ = main_webview.evaluate_script(&format!(
                                    "window.showControllerDevices && window.showControllerDevices({json});"
                                ));
                            }
                        }
                    }
                    other if other == "open_controller" || other.starts_with("open_controller:") => {
                        let fingerprint = other.strip_prefix("open_controller:")
                            .filter(|value| value.len() == 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
                        if other != "open_controller" && fingerprint.is_none() {
                            return;
                        }
                        if let Err(error) = std::env::current_exe().and_then(|exe| {
                            let mut process = std::process::Command::new(exe);
                            process.arg("--controller");
                            if let Some(fingerprint) = fingerprint {
                                process.arg(format!("--connect-fingerprint={fingerprint}"));
                            }
                            process.spawn()
                        }) {
                            show_error_dialog(&format!("无法启动 Strata 主控：{error}"));
                        }
                    }
                    "close" => {
                        if has_tray && srv_ev.store.state().settings.minimize_to_tray {
                            set_host_visible(false);
                        } else {
                            srv_ev.graceful_shutdown();
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    other if other.starts_with("js_err:") => {
                        error!("UI JS error: {other}");
                    }
                    _ => {}
                },
                AppEvent::TrayShow => {
                    set_host_visible(true);
                }
                AppEvent::TrayCopyCode => {
                    let code = srv_ev.store.state().device_code;
                    let formatted = if code.len() == 9 {
                        format!("{} {} {}", &code[0..3], &code[3..6], &code[6..9])
                    } else {
                        code
                    };
                    std::thread::spawn(move || {
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        let script = format!("Set-Clipboard -Value '{formatted}'");
                        let _ = std::process::Command::new("powershell")
                            .creation_flags(CREATE_NO_WINDOW)
                            .args(["-NoProfile", "-Command", &script])
                            .status();
                    });
                }
                AppEvent::TrayRefreshPin => {
                    srv_ev.store.refresh_pin();
                    let s_bg = shared_ev.clone();
                    std::thread::spawn(move || s_bg.refresh_snapshot_now());
                }
                AppEvent::TrayDisconnect => {
                    if !tray_disconnect_pending && srv_ev.store.telemetry().connected {
                        tray_disconnect_pending = true;
                        update_tray(true, true, false);
                        let host = srv_ev.clone();
                        let request_proxy = proxy.clone();
                        std::thread::spawn(move || {
                            let result = host.disconnect_and_confirm(Duration::from_secs(4));
                            if let Err(error) = &result {
                                warn!("Tray disconnect not confirmed by host: {error:?}");
                            }
                            let _ = request_proxy.send_event(AppEvent::TrayDisconnectFinished {
                                confirmed: result.is_ok(),
                            });
                        });
                    }
                }
                AppEvent::TrayDisconnectFinished { confirmed } => {
                    tray_disconnect_pending = false;
                    update_tray(srv_ev.store.telemetry().connected, false, !confirmed);
                }
                AppEvent::TrayQuit => {
                    srv_ev.graceful_shutdown();
                    *control_flow = ControlFlow::Exit;
                }
                AppEvent::SyncSessionStatus => {
                    let connected = srv_ev.store.telemetry().connected;
                    update_tray(connected, tray_disconnect_pending, false);
                }
            },
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } if window_id == main_id => {
                if has_tray && srv_ev.store.state().settings.minimize_to_tray {
                    set_host_visible(false);
                } else {
                    srv_ev.graceful_shutdown();
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tray_tests {
    use super::tray_session_text;

    #[test]
    fn tray_disconnect_feedback_uses_live_session_state() {
        assert!(tray_session_text(true, true, false).0.contains("等待宿主确认"));
        assert!(tray_session_text(true, false, true).0.contains("仍在被控"));
        assert!(tray_session_text(true, false, true).1.contains("重试"));
        assert!(tray_session_text(false, false, true).0.contains("等待连接"));
        assert!(tray_session_text(true, false, false).0.contains("正在被控"));
    }
}

#[cfg(test)]
mod turn_status_tests {
    use super::*;
    use lumadesk_net::turn::TurnIceCredentials;
    use std::{fs, time::Instant};

    #[test]
    fn turn_save_and_status_agree_when_discovery_snapshot_is_stale() {
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("strata-turn-status-{}-{run}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let config = directory.join("host.json");
        let store = HostStateStore::load_or_create(&config);
        store
            .save_turn_config(
                serde_json::from_value(serde_json::json!({
                    "turn_mode": "custom",
                    "turn_server_url": "turn:127.0.0.1:3478",
                    "turn_username": "fixture",
                    "turn_credential": "fixture",
                }))
                .unwrap(),
            )
            .unwrap();
        let relay = "127.0.0.1:3478".parse().unwrap();
        let server = Arc::new(HostServer::new(store.clone()));
        server.turn_mgr.install_allocation(
            relay,
            relay,
            TurnIceCredentials {
                turn_url: format!("turn:{relay}"),
                username: "fixture".into(),
                credential: "fixture".into(),
            },
            "fixture".into(),
            "fixture".into(),
            [0; 16],
            600,
        );
        let shared = Arc::new(UiShared {
            device_group: device_group::DeviceGroup::new(server.clone()),
            server,
            thumb_bytes: Mutex::new(Vec::new()),
            snapshot: Mutex::new(None),
            firewall_rule_ok: AtomicBool::new(false),
            ipv6_binding_disabled: AtomicBool::new(false),
            window_visible: AtomicBool::new(true),
        });
        shared.refresh_snapshot_now();
        let cached = shared.snapshot.lock().unwrap().clone().unwrap();
        let request = |method, path, body: &[u8]| {
            handle_custom_protocol(
                &shared,
                wry::http::Request::builder()
                    .method(method)
                    .uri(path)
                    .body(body.to_vec())
                    .unwrap(),
            )
        };
        let status = || {
            let response = request("GET", "/api/status", b"");
            assert_eq!(response.status().as_u16(), 200);
            serde_json::from_slice::<HostRuntimeSnapshot>(response.body()).unwrap()
        };
        let mode = || {
            let response = request("GET", "/api/settings", b"");
            assert_eq!(response.status().as_u16(), 200);
            serde_json::from_slice::<serde_json::Value>(response.body()).unwrap()
        };
        let off = || request("POST", "/api/turn-config", br#"{"turn_mode":"off"}"#);

        let on = status();
        assert!(on.network_health.turn_relay_active);
        assert!(on.network_health.ipv6_diagnostic.contains("自定义中继在线"));
        let old_pairing: PairingQrPayload = serde_json::from_str(&on.qr_payload_json).unwrap();
        assert_eq!(old_pairing.turn_relay.as_deref(), Some("127.0.0.1:3478"));

        let saved = directory.join("host.saved.json");
        fs::rename(&config, &saved).unwrap();
        fs::create_dir(&config).unwrap();
        assert_eq!(off().status().as_u16(), 500);
        assert_eq!(mode()["turn_mode"], "custom");
        assert!(status().network_health.turn_relay_active);
        fs::remove_dir(&config).unwrap();
        fs::rename(&saved, &config).unwrap();
        let reply = off();
        assert_eq!(reply.status().as_u16(), 200);
        assert_eq!(mode()["turn_mode"], "off");
        assert!(!mode()["turn_credential_dpapi_b64"]
            .as_str()
            .unwrap()
            .is_empty());
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(persisted["settings"]["turn_mode"], "off");

        // Let the background refresh finish, then reproduce a read from the older discovery snapshot.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let refreshed = shared
                .snapshot
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|snap| snap.settings.turn_mode == "off");
            if refreshed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "background snapshot refresh did not finish"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        *shared.snapshot.lock().unwrap() = Some(cached);
        let after = status();
        let pairing: PairingQrPayload = serde_json::from_str(&after.qr_payload_json).unwrap();
        let stale_text = after
            .network_health
            .ipv6_diagnostic
            .contains("自定义中继在线");
        let stale_payload = pairing.turn_relay.is_some();
        let stale_svg = after.qr_svg == on.qr_svg;
        println!("Stale relay diagnostic: {stale_text}; stale pairing payload: {stale_payload}; stale QR image: {stale_svg}");
        assert!(!after.network_health.turn_relay_active);
        assert!(after.network_health.turn_relay_addr.is_none());
        assert!(
            !stale_text && !stale_payload && !stale_svg,
            "status still exposes the closed relay"
        );
        assert_eq!(pairing.host_id, old_pairing.host_id);
        assert_eq!(pairing.ips, old_pairing.ips);
        assert_eq!(pairing.pin, old_pairing.pin);

        // Verify PIN and hostname mutations immediately re-render QR without waiting for background snapshot refresh
        let new_pin = shared.server.store.refresh_pin();
        shared.server.store.set_host_name("Strata-V3-Host".into());
        let live_after_pin = status();
        assert_eq!(live_after_pin.pin, new_pin);
        assert_eq!(live_after_pin.host_name, "Strata-V3-Host");
        let qr_after_pin: PairingQrPayload =
            serde_json::from_str(&live_after_pin.qr_payload_json).unwrap();
        assert_eq!(qr_after_pin.pin, new_pin);
        assert_eq!(qr_after_pin.name, "Strata-V3-Host");
        assert_ne!(live_after_pin.qr_svg, after.qr_svg);

        fs::remove_file(config).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
