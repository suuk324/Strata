#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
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
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, FindWindowW, GetWindowThreadProcessId, MessageBoxW,
    PostMessageW, RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    GWLP_WNDPROC, MB_ICONERROR, MB_OK, SW_RESTORE, WNDPROC,
};

const UI_HTML: &str = include_str!("ui.html");
const OVERLAY_HTML: &str = include_str!("overlay.html");
const BRAND_ICON_64_PNG: &[u8] = include_bytes!("../assets/strata_64.png");
const TRAY_ICON_32_RGBA: &[u8] = include_bytes!("../assets/tray_icon_32x32.rgba");

const GRACEFUL_UPGRADE_MSG: PCWSTR = w!("Strata_GracefulShutdownForUpgrade");
const SHOW_MAIN_WINDOW_MSG: PCWSTR = w!("Strata_ShowMainWindow");
static UPGRADE_MSG_ID: AtomicU32 = AtomicU32::new(0);
static SHOW_MSG_ID: AtomicU32 = AtomicU32::new(0);
static PREV_MAIN_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static UPGRADE_PROXY: Mutex<Option<tao::event_loop::EventLoopProxy<AppEvent>>> = Mutex::new(None);

unsafe extern "system" fn main_upgrade_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let upgrade_id = UPGRADE_MSG_ID.load(Ordering::Acquire);
    if upgrade_id != 0 && msg == upgrade_id {
        if let Some(proxy) = UPGRADE_PROXY.lock().ok().and_then(|g| g.clone()) {
            let _ = proxy.send_event(AppEvent::TrayQuit);
        }
        return LRESULT(0);
    }
    let show_id = SHOW_MSG_ID.load(Ordering::Acquire);
    if show_id != 0 && msg == show_id {
        if let Some(proxy) = UPGRADE_PROXY.lock().ok().and_then(|g| g.clone()) {
            let _ = proxy.send_event(AppEvent::TrayShow);
        }
        return LRESULT(0);
    }
    let prev = PREV_MAIN_WNDPROC.load(Ordering::Acquire);
    if prev != 0 {
        let prev_proc: WNDPROC = std::mem::transmute(prev);
        return CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn install_upgrade_shutdown_hook(hwnd: HWND, proxy: tao::event_loop::EventLoopProxy<AppEvent>) {
    unsafe {
        let msg_id = RegisterWindowMessageW(GRACEFUL_UPGRADE_MSG);
        let show_id = RegisterWindowMessageW(SHOW_MAIN_WINDOW_MSG);
        if msg_id == 0 || hwnd.0.is_null() {
            return;
        }
        *UPGRADE_PROXY.lock().unwrap() = Some(proxy);
        UPGRADE_MSG_ID.store(msg_id, Ordering::Release);
        if show_id != 0 {
            SHOW_MSG_ID.store(show_id, Ordering::Release);
        }
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            main_upgrade_wnd_proc as *const () as isize,
        );
        if prev != 0 {
            PREV_MAIN_WNDPROC.store(prev, Ordering::Release);
        }
    }
}

fn query_process_exe_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(process);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..size as usize])))
    }
}

fn normalize_exe_path(path: &std::path::Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy();
    s.strip_prefix(r"\\?\")
        .unwrap_or(&s)
        .to_ascii_lowercase()
}

fn exe_paths_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    normalize_exe_path(a) == normalize_exe_path(b)
}

struct SingleInstanceGuard {
    _handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Ensures only one Strata Host GUI process runs per user session.
    /// - Same exe path: brings existing window to foreground and returns `None`.
    /// - Different exe path (upgrade): sends `Strata_GracefulShutdownForUpgrade` to old instance and waits up to 5s for the mutex.
    fn acquire() -> Option<Self> {
        Self::acquire_named(w!("Global\\Strata_SingleInstance_V2"), w!("Strata Remote"))
            .ok()
            .flatten()
    }

    fn acquire_named(mutex: PCWSTR, window_title: PCWSTR) -> windows::core::Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(None, false, mutex)?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Ok(Some(Self { _handle: handle }));
            }
            let _ = CloseHandle(handle);

            let existing_hwnd = FindWindowW(None, window_title)
                .ok()
                .filter(|h| !h.0.is_null());
            if let Some(hwnd) = existing_hwnd {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                let old_exe = query_process_exe_path(pid);
                let cur_exe = std::env::current_exe().ok();
                let different_binary = matches!(
                    (&old_exe, &cur_exe),
                    (Some(old), Some(cur)) if !exe_paths_match(old, cur)
                );
                let is_self_update =
                    different_binary || std::env::args_os().any(|arg| arg == "--updated-from");

                if is_self_update {
                    info!(
                        "Existing Strata Host ({:?}) superseded by update ({:?}); requesting graceful upgrade shutdown",
                        old_exe, cur_exe
                    );
                    let upgrade_msg = RegisterWindowMessageW(GRACEFUL_UPGRADE_MSG);
                    if upgrade_msg != 0 {
                        let _ = PostMessageW(hwnd, upgrade_msg, WPARAM(0), LPARAM(0));
                    }
                    // Wait up to 12s (exceeding graceful_shutdown's max ~11s) for clean handoff.
                    let deadline = std::time::Instant::now() + Duration::from_secs(12);
                    while std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(100));
                        if let Ok(next_handle) = CreateMutexW(None, false, mutex) {
                            if GetLastError() != ERROR_ALREADY_EXISTS {
                                return Ok(Some(Self { _handle: next_handle }));
                            }
                            let _ = CloseHandle(next_handle);
                        }
                    }
                    warn!("Timed out waiting 12s for previous Strata Host instance to exit; restoring existing window");
                }

                let show_msg = RegisterWindowMessageW(SHOW_MAIN_WINDOW_MSG);
                if show_msg != 0 {
                    let _ = PostMessageW(hwnd, show_msg, WPARAM(0), LPARAM(0));
                }
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
            Ok(None)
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
    lan_watcher: strata_win_player::discovery::LanDiscoveryWatcher,
    player: Mutex<Option<Arc<strata_win_player::session::PlayerSessionHandle>>>,
    ui_proxy: Mutex<Option<tao::event_loop::EventLoopProxy<AppEvent>>>,
    server: Arc<HostServer>,
    updater: Arc<lumadesk_net::updater::UpdateManager>,
    thumb_bytes: Mutex<Vec<u8>>,
    snapshot: Mutex<Option<HostRuntimeSnapshot>>,
    firewall_rule_ok: AtomicBool,
    ipv6_binding_disabled: AtomicBool,
    window_visible: AtomicBool,
}

impl UiShared {
    fn is_remote_connected(&self) -> bool {
        self.device_group.has_active_session()
    }

    fn effective_telemetry(&self) -> lumadesk_net::state::StreamTelemetry {
        let mut tel = self.server.store.telemetry();
        if !tel.connected {
            if let Some(v5) = self.device_group.live_v5_summary() {
                tel.connected = true;
                tel.client_name = Some(v5.peer_name);
                tel.client_addr = Some(format!("{} · {}", v5.mode, v5.route));
                tel.transport = Some(if v5.is_relay {
                    lumadesk_net::state::SessionTransport::Relay
                } else {
                    lumadesk_net::state::SessionTransport::Direct
                });
                tel.fps = v5.fps;
                tel.bitrate_mbps = v5.bitrate_mbps;
                tel.rtt_ms = v5.rtt_ms;
                tel.loss_pct = v5.loss_pct;
                tel.jitter_ms = v5.jitter_ms;
            }
        }
        tel
    }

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
        snap.telemetry = self.effective_telemetry();
        snap.network_health.firewall_rule_ok = self.firewall_rule_ok.load(Ordering::Relaxed);
        snap.network_health.ipv6_binding_disabled =
            self.ipv6_binding_disabled.load(Ordering::Relaxed);
        snap.network_health.stun_public_addr = self.server.live_stun_public_addr();
        snap.network_health.nat_type = self.server.live_nat_type();
        snap.network_health.upnp_public_addr = self.server.live_upnp_public_addr();
        let relay_addr = if snap.settings.turn_mode == "off" {
            None
        } else {
            self.server.live_turn_relay_addr()
        };
        // A cached discovery snapshot can outlive a TURN, PIN, hostname, or port change.
        // Temporary assist pairing QR must NEVER include group_code/group_worker so scanning it stays one-time only.
        if let Ok(mut payload) = serde_json::from_str::<PairingQrPayload>(&snap.qr_payload_json) {
            let qr_dirty = payload.turn_relay != relay_addr
                || payload.pin != snap.pin
                || payload.name != snap.host_name
                || payload.port != snap.settings.media_port
                || payload.device_code != snap.device_code
                || !payload.assist_only
                || payload.group_code.is_some()
                || payload.group_worker.is_some();
            if qr_dirty {
                payload.turn_relay = relay_addr.clone();
                payload.pin = snap.pin.clone();
                payload.name = snap.host_name.clone();
                payload.port = snap.settings.media_port;
                payload.device_code = snap.device_code.clone();
                payload.assist_only = true;
                payload.group_code = None;
                payload.group_worker = None;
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
    // Temporary assist pairing QR is strictly one-time assist only and never leaks device space credentials.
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
        assist_only: true,
        group_code: None,
        group_worker: None,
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
        telemetry: shared.effective_telemetry(),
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
        && matches!(request.uri().path(), "/api/mic-status" | "/api/update/check"))
        || (request.method() == wry::http::Method::POST
            && matches!(
                request.uri().path(),
                "/api/disconnect"
                    | "/api/net-self-test"
                    | "/api/turn-test"
                    | "/api/worker-test"
                    | "/api/revoke"
                    | "/api/autostart"
                    | "/api/create-shortcut"
                    | "/api/export-diagnostics"
                    | "/api/toggle-privacy"
                    | "/api/toggle-input-pause"
                    | "/api/firewall"
                    | "/api/network-init"
                    | "/api/one-click-network-init"
                    | "/api/enable-ipv6"
                    | "/api/update/install"
                    | "/api/v5/diagnose"
                    | "/api/v5/group/remove-device"
                    | "/api/v5/wol"
                    | "/api/v5/connect"
                    | "/api/player/pick-upload"
                    | "/api/player/disconnect"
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
    if method == "GET" && path == "/overlay.html" {
        return build_resp(200, "text/html; charset=utf-8", OVERLAY_HTML.as_bytes().to_vec());
    }
    if path.starts_with("/api/player/") {
        return player_bridge::handle_player_api(shared, method, path, request.body());
    }

    if path.starts_with("/api/v5/") {
        let origin = request.headers().get("origin").and_then(|value| value.to_str().ok());
        let local_origin = origin.is_none_or(|value| matches!(value, "http://lumadesk.localhost" | "lumadesk://localhost"));
        let json_type = request.headers().get("content-type").and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/json"));
        if !local_origin || request.body().len() > 8192 {
            return group_response(Err(anyhow::anyhow!("无效的 v5 本地请求")));
        }
        return group_response(match (method, path) {
            ("GET", "/api/v5/status") => shared.device_group.v5_status(),
            ("GET", "/api/v5/lan-peers") => Ok(serde_json::json!({ "peers": shared.lan_watcher.snapshot() })),
            ("POST", "/api/v5/diagnose") => shared.device_group.v5_diagnose(),
            ("POST", "/api/v5/group/remove-device") if json_type => shared.device_group.v5_remove_device(request.body()),
            ("POST", "/api/v5/wol") if json_type => shared.device_group.v5_send_wol(request.body()),
            ("POST", "/api/v5/connect") if json_type => player_bridge::handle_v5_connect(shared, request.body()),
            _ => Err(anyhow::anyhow!("不支持的 v5 请求")),
        });
    }

    if let Some(action) = path.strip_prefix("/api/group/") {
        let valid_method = match action {
            "status" | "code" => method == "GET",
            "export" => matches!(method, "GET" | "POST"),
            _ => method == "POST",
        };
        let json_type = request.headers().get("content-type")
            .and_then(|value| value.to_str().ok()).is_some_and(|value| value.starts_with("application/json"));
        let origin = request.headers().get("origin").and_then(|value| value.to_str().ok());
        let local_origin = origin.is_none_or(|origin| matches!(origin, "http://lumadesk.localhost" | "lumadesk://localhost" | "https://strata-webrtc.localhost"));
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
            let settings = server.store.state().settings;
            let preferred = settings.mic_target_device_id;
            let pref_opt = (!preferred.trim().is_empty()).then_some(preferred.as_str());
            let status = lumadesk_audio::mic_render::probe_virtual_mic_status_with_fallback(
                pref_opt,
                settings.mic_direct_speaker_fallback,
            );
            let body = serde_json::to_vec(&status).unwrap_or_else(|_| b"{}".to_vec());
            build_resp(200, "application/json; charset=utf-8", body)
        }
        ("GET", "/api/update/status") => {
            let body = serde_json::to_vec(&shared.updater.snapshot()).unwrap_or_else(|_| b"{}".to_vec());
            build_resp(200, "application/json; charset=utf-8", body)
        }
        ("GET", "/api/update/check") => {
            let snap = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(shared.updater.check_for_update()),
                Err(err) => {
                    let mut st = shared.updater.snapshot();
                    st.state = lumadesk_net::updater::UpdateState::Error;
                    st.message = Some(format!("无法启动更新检查: {err}"));
                    st
                }
            };
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            build_resp(200, "application/json; charset=utf-8", body)
        }
        ("POST", "/api/update/install") => {
            let cur = shared.updater.snapshot();
            if !matches!(
                cur.state,
                lumadesk_net::updater::UpdateState::Downloading
                    | lumadesk_net::updater::UpdateState::Verifying
            ) {
                let upd = shared.updater.clone();
                std::thread::Builder::new()
                    .name("strata-updater".into())
                    .spawn(move || {
                        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                            rt.block_on(upd.install_update());
                        }
                    })
                    .ok();
            }
            let body = serde_json::to_vec(&shared.updater.snapshot()).unwrap_or_else(|_| b"{}".to_vec());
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
                    } else if shared.is_remote_connected() {
                        lumadesk_net::privacy::apply_privacy_mode(&settings.privacy_mode);
                    }
                    shared.device_group.apply_host_privacy(&settings.privacy_mode);
                }
                if prev.host_mute_enabled != settings.host_mute_enabled
                    && shared.is_remote_connected()
                {
                    if shared.device_group.live_v5_summary().is_some() {
                        shared.device_group.apply_host_mute(settings.host_mute_enabled);
                    } else if settings.host_mute_enabled {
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
                let port_changed = prev.media_port != settings.media_port;
                std::thread::spawn(move || {
                    if port_changed {
                        s_bg.refresh_system_net_checks();
                    }
                    s_bg.refresh_snapshot_now();
                });
                server.notify_host_state_changed();
                if prev.theme != settings.theme {
                    if let Some(proxy) = shared.ui_proxy.lock().unwrap().as_ref() {
                        let _ = proxy.send_event(AppEvent::SyncOverlayTheme);
                    }
                }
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
            let (status, body) = match shared.device_group.disconnect_active_and_confirm(Duration::from_secs(4)) {
                Ok(()) => {
                    if shared.is_remote_connected() {
                        (409, serde_json::json!({"ok": false, "message": "宿主仍报告有远程连接，请核对后重试"}))
                    } else {
                        if let Some(proxy) = shared.ui_proxy.lock().unwrap().as_ref() {
                            let _ = proxy.send_event(AppEvent::SyncSessionStatus);
                        }
                        shared.refresh_snapshot_now();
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
                if shared.is_remote_connected() {
                    lumadesk_net::privacy::apply_privacy_mode("black");
                }
            } else {
                st.privacy_mode = "off".to_string();
                lumadesk_net::privacy::disable_privacy_curtain();
            }
            let next_mode = st.privacy_mode.clone();
            server.store.update_settings(st);
            shared.device_group.apply_host_privacy(&next_mode);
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
                        || url.starts_with("https://deploy.workers.cloudflare.com/")
                        || url.starts_with("https://github.com/suuk324/StrataRemote")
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
            let msg = configure_windows_firewall(server);
            info!("Firewall action completed: {msg}");
            shared.refresh_system_net_checks();
            shared.refresh_snapshot_now();
            let fw_ok = shared.firewall_rule_ok.load(Ordering::Relaxed);
            let body = serde_json::json!({
                "ok": fw_ok,
                "firewall_rule_ok": fw_ok,
                "message": msg,
            })
            .to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/network-init" | "/api/one-click-network-init") => {
            let msg = run_one_click_network_init(server);
            info!("One-click network init completed: {msg}");
            shared.refresh_system_net_checks();
            shared.refresh_snapshot_now();
            let fw_ok = shared.firewall_rule_ok.load(Ordering::Relaxed);
            let v6_disabled = shared.ipv6_binding_disabled.load(Ordering::Relaxed);
            let body = serde_json::json!({
                "ok": fw_ok && !v6_disabled,
                "firewall_rule_ok": fw_ok,
                "ipv6_binding_disabled": v6_disabled,
                "message": msg,
            })
            .to_string();
            build_resp(200, "application/json; charset=utf-8", body.into_bytes())
        }
        ("POST", "/api/enable-ipv6") => {
            enable_windows_ipv6_binding();
            std::thread::sleep(Duration::from_millis(800));
            shared.refresh_system_net_checks();
            shared.refresh_snapshot_now();
            let v6_disabled = shared.ipv6_binding_disabled.load(Ordering::Relaxed);
            let body = serde_json::json!({
                "ok": !v6_disabled,
                "ipv6_binding_disabled": v6_disabled,
                "message": if !v6_disabled {
                    "已开启物理网卡 IPv6 并完成状态刷新"
                } else {
                    "物理网卡 IPv6 启用未生效或管理员授权被取消"
                }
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
                "已在桌面创建「Strata Remote」快捷方式"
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
        ("POST", "/api/worker-test") => {
            let raw_worker = serde_json::from_str::<serde_json::Value>(&body_str)
                .ok()
                .and_then(|v| {
                    v.get("worker")
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            let res = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match rt {
                    Ok(r) => r.block_on(strata_core::hub::probe_worker_connectivity(&raw_worker)),
                    Err(e) => strata_core::hub::WorkerProbeResult {
                        ok: false,
                        mode: if lumadesk_proto::signaling::sanitize_worker_url(&raw_worker)
                            .is_empty()
                        {
                            "emqx_default".into()
                        } else {
                            "custom_worker".into()
                        },
                        worker: lumadesk_proto::signaling::sanitize_worker_url(&raw_worker)
                            .trim_end_matches('/')
                            .to_string(),
                        rtt_ms: None,
                        message: format!("创建异步运行时失败: {e}"),
                    },
                }
            })
            .join()
            .unwrap_or_else(|_| strata_core::hub::WorkerProbeResult {
                ok: false,
                mode: "error".into(),
                worker: String::new(),
                rtt_ms: None,
                message: "Worker 连通性测试线程异常退出".into(),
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

#[cfg_attr(not(test), allow(dead_code))]
fn evaluate_firewall_profile_coverage(
    active_mask: u32,
    program_in: u32,
    program_out: u32,
    media_in: u32,
) -> bool {
    let required = if (active_mask & 7) == 0 { 6 } else { active_mask & 7 };
    (program_in & program_out & media_in & required) == required
}

fn probe_firewall_rule_ok(port: u16) -> bool {
    use std::os::windows::process::CommandExt;
    let Some(program) = firewall_program_literal() else { return false; };
    let script = format!(r#"
$ErrorActionPreference = 'Stop'
$policy = New-Object -ComObject HNetCfg.FwPolicy2
$active = ($policy.CurrentProfileTypes -band 7)
if ($active -eq 0) {{ $active = 6 }}
$normProg = [System.IO.Path]::GetFullPath('{program}')
$programIn = 0
$programOut = 0
$mediaIn = 0
foreach ($bit in 1,2,4) {{
    if (($active -band $bit) -ne 0) {{
        if (-not $policy.FirewallEnabled($bit)) {{
            $programIn = $programIn -bor $bit
            $programOut = $programOut -bor $bit
            $mediaIn = $mediaIn -bor $bit
        }}
        if ($policy.DefaultInboundAction($bit) -eq 1) {{
            $programIn = $programIn -bor $bit
            $mediaIn = $mediaIn -bor $bit
        }}
        if ($policy.DefaultOutboundAction($bit) -eq 1) {{
            $programOut = $programOut -bor $bit
        }}
    }}
}}
function Test-PortMatch([string]$portsRaw, [int]$targetPort) {{
    if ([string]::IsNullOrWhiteSpace($portsRaw) -or $portsRaw -eq '*') {{ return $true }}
    foreach ($tok in ($portsRaw -split ',\s*')) {{
        if ($tok -eq "$targetPort") {{ return $true }}
        if ($tok -match '^(\d+)-(\d+)$') {{
            $lo = [int]$matches[1]; $hi = [int]$matches[2]
            if ($targetPort -ge $lo -and $targetPort -le $hi) {{ return $true }}
        }}
    }}
    return $false
}}
foreach ($rule in $policy.Rules) {{
    if (-not $rule.Enabled -or $rule.Action -ne 1) {{ continue }}
    $rawPath = [string]$rule.ApplicationName
    $normPath = ''
    if (-not [string]::IsNullOrWhiteSpace($rawPath)) {{
        try {{
            $normPath = [System.IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($rawPath))
        }} catch {{
            $normPath = [Environment]::ExpandEnvironmentVariables($rawPath)
        }}
    }}
    $protoOk = ($rule.Protocol -eq 256 -or $rule.Protocol -eq 17)
    if ($protoOk -and $normPath -and $normPath.Equals($normProg, [System.StringComparison]::OrdinalIgnoreCase)) {{
        if ($rule.Direction -eq 1) {{
            $programIn = $programIn -bor $rule.Profiles
            if (Test-PortMatch ([string]$rule.LocalPorts) {port}) {{
                $mediaIn = $mediaIn -bor $rule.Profiles
            }}
        }}
        if ($rule.Direction -eq 2) {{ $programOut = $programOut -bor $rule.Profiles }}
    }}
    if (-not $normPath -and -not $rule.ServiceName -and $rule.Direction -eq 1 -and $protoOk) {{
        if (Test-PortMatch ([string]$rule.LocalPorts) {port}) {{
            $mediaIn = $mediaIn -bor $rule.Profiles
            $programIn = $programIn -bor $rule.Profiles
        }}
    }}
}}
if (((($programIn -bor $mediaIn) -band $mediaIn -band $programOut) -band $active) -ne $active) {{ exit 1 }}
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
$normProg = [System.IO.Path]::GetFullPath('{program}')
foreach ($direction in 'Inbound','Outbound') {{
    $name = "Strata-Program-$direction"
    $rule = Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
    if ($rule) {{
        $rule | Set-NetFirewallRule -Enabled True -Profile Any -Action Allow -Direction $direction -Program $normProg
    }} else {{
        New-NetFirewallRule -Name $name -DisplayName "Strata program ($direction)" -Profile Any -Direction $direction -Action Allow -Program $normProg | Out-Null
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
    // Inspect ONLY the active internet-routed adapter (lowest metric default route) so unused
    // VMware/Hyper-V/Bluetooth adapters without IPv6 never trigger false-positive banners.
    let script = "$r = Get-NetRoute -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | Where-Object { $_.NextHop -ne '0.0.0.0' } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | Select-Object -First 1; \
                  if (-not $r) { $r = Get-NetRoute -DestinationPrefix '::/0' -ErrorAction SilentlyContinue | Where-Object { $_.NextHop -ne '::' } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | Select-Object -First 1 }; \
                  if (-not $r) { 'OK'; exit 0 }; \
                  $a = Get-NetAdapter -InterfaceIndex $r.InterfaceIndex -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq 'Up' -and ($_.MediaType -match '802' -or $_.NdisPhysicalMedium -in @(1,9,14)) }; \
                  if ($a) { $d = $a | Get-NetAdapterBinding -ComponentID ms_tcpip6 -ErrorAction SilentlyContinue | Where-Object { -not $_.Enabled }; \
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
         $lnk = $ws.CreateShortcut([Environment]::GetFolderPath('Desktop') + '\\Strata Remote.lnk'); \
         $lnk.TargetPath = '{exe_str}'; \
         $lnk.WorkingDirectory = '{work_dir}'; \
         $lnk.IconLocation = '{exe_str},0'; \
         $lnk.Description = 'Strata Remote 远程控制'; \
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

enum AppEvent {
    Ipc(String),
    OverlayIpc(String),
    StartPlayer(Box<strata_win_player::session::ConnectTarget>),
    StopPlayer(String),
    TogglePlayerFullscreen,
    SetPlayerRelativeMouse(bool),
    SyncOverlayTheme,
    PollOverlayTimer,
    PlayerNotify(strata_win_player::session::PlayerUiNotification),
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
        ("Strata Remote — 正在等待宿主确认断开", "正在断开远程连接…")
    } else if connected && disconnect_failed {
        ("Strata Remote — 断开未确认，仍在被控", "断开未确认 · 重试断开")
    } else if connected {
        ("Strata Remote — 正在被控，可右键断开", "断开当前远程连接")
    } else {
        ("Strata Remote — 等待连接", "断开当前远程连接")
    }
}

fn format_tray_tooltip(
    shared: &UiShared,
    connected: bool,
    disconnect_pending: bool,
    disconnect_failed: bool,
) -> (String, &'static str) {
    let (base_tip, label) = tray_session_text(connected, disconnect_pending, disconnect_failed);
    if connected && !disconnect_pending && !disconnect_failed {
        let tel = shared.effective_telemetry();
        let peer = tel.client_name.unwrap_or_else(|| "远端设备".to_string());
        let route = tel.client_addr.unwrap_or_else(|| match tel.transport {
            Some(lumadesk_net::state::SessionTransport::Relay) => "TURN 中继".to_string(),
            _ => "直连".to_string(),
        });
        return (
            format!("Strata Remote — 正在被控：{peer}（{route} · {:.0}ms）", tel.rtt_ms),
            label,
        );
    }
    (base_tip.to_string(), label)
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
    let title: Vec<u16> = "Strata Remote — 启动失败\0".encode_utf16().collect();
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

mod device_group;
mod group_capture;
mod group_session;
mod player_bridge;

fn main() {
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
    lumadesk_net::updater::cleanup_stale_old_binaries();

    let _instance_guard = if !headless {
        match SingleInstanceGuard::acquire() {
            Some(g) => Some(g),
            None => {
                info!("Another Strata Remote Host instance is already running; brought to foreground.");
                return Ok(());
            }
        }
    } else {
        None
    };

    let store = HostStateStore::load_or_create(config_file_path());
    let server = Arc::new(HostServer::new(store.clone()));
    let init_st = store.state();
    let lan_watcher = strata_win_player::discovery::LanDiscoveryWatcher::start(
        init_st.host_id,
        init_st.device_code,
    );

    let shared = Arc::new(UiShared {
        device_group: device_group::DeviceGroup::new(server.clone()),
        lan_watcher,
        player: Mutex::new(None),
        ui_proxy: Mutex::new(None),
        server: server.clone(),
        updater: Arc::new(lumadesk_net::updater::UpdateManager::new()),
        thumb_bytes: Mutex::new(Vec::new()),
        snapshot: Mutex::new(None),
        firewall_rule_ok: AtomicBool::new(true),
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
                shared_bg.refresh_system_net_checks();
                shared_bg.refresh_snapshot_now();
                let mut tick: u64 = 0;
                let mut last_net_check = std::time::Instant::now();
                loop {
                    std::thread::sleep(Duration::from_millis(1200));
                    if last_net_check.elapsed() >= Duration::from_secs(30) {
                        shared_bg.refresh_system_net_checks();
                        last_net_check = std::time::Instant::now();
                    }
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

    {
        let updater_bg = shared.updater.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            let _ = updater_bg.check_for_update().await;
        });
    }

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
    *shared.ui_proxy.lock().unwrap() = Some(proxy.clone());

    let (rgba, iw, ih) = build_brand_rgba_icon();
    let win_icon = WinIcon::from_rgba(rgba.clone(), iw, ih).ok();
    let tray_img = TrayIconImg::from_rgba(rgba, iw, ih).context("构建系统托盘图标失败")?;

    let tray_menu = Menu::new();
    let item_show = MenuItem::new("打开 Strata Remote", true, None);
    let item_copy = MenuItem::new("复制本机 9 位设备码", true, None);
    let item_pin = MenuItem::new("刷新安全验证码", true, None);
    let item_disc = MenuItem::new("断开当前远程连接", false, None);
    let item_quit = MenuItem::new("退出 Strata Remote", true, None);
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
        .with_tooltip("Strata Remote — 等待连接")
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
        .with_title("Strata Remote")
        .with_decorations(false)
        .with_window_icon(win_icon)
        .with_inner_size(LogicalSize::new(1080.0, 700.0))
        .with_min_inner_size(LogicalSize::new(880.0, 580.0))
        .build(&event_loop)
        .context("创建主窗口失败")?;

    let main_hwnd = HWND(main_window.hwnd() as *mut core::ffi::c_void);
    install_upgrade_shutdown_hook(main_hwnd, proxy.clone());
    unsafe {
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            main_hwnd,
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

    let proxy_overlay = proxy.clone();
    let shared_overlay = shared.clone();
    let overlay_webview = WebViewBuilder::with_web_context(&mut main_web_ctx)
        .with_asynchronous_custom_protocol("lumadesk".into(), move |_id, req, responder| {
            respond_custom_protocol(&shared_overlay, req, responder);
        })
        .with_url("lumadesk://localhost/overlay.html")
        .with_transparent(true)
        .with_visible(false)
        .with_ipc_handler(move |req| {
            let _ = proxy_overlay.send_event(AppEvent::OverlayIpc(req.body().to_string()));
        })
        .build_as_child(&main_window)
        .context("初始化嵌入式播放器悬浮控制条失败")?;

    let (main_webview_hwnd, overlay_hwnd) =
        player_bridge::resolve_main_and_overlay_hwnds(main_hwnd, &main_webview, &overlay_webview);

    // Never spawn a separate floating ball/pill window on the Windows desktop during hosted sessions.
    // Connection state and one-click disconnect remain available in the system tray and main window.

    info!("Strata Remote Desktop GUI initialized and visible.");

    // Keep the local indicator and tray actions synchronized with the live session (legacy + v5).
    {
        let shared_watch = shared.clone();
        let proxy_watch = proxy.clone();
        rt.spawn(async move {
            let mut last_vis = false;
            let mut last_summary: Option<String> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(600)).await;
                let cur = shared_watch.is_remote_connected();
                let summary_key = shared_watch
                    .device_group
                    .live_v5_summary()
                    .map(|s| format!("{}:{}:{}", s.peer_name, s.route, s.rtt_ms as u32));
                if cur != last_vis || (cur && summary_key != last_summary) {
                    last_vis = cur;
                    last_summary = summary_key;
                    let _ = proxy_watch.send_event(AppEvent::SyncSessionStatus);
                }
            }
        });
    }

    let main_id = main_window.id();
    let srv_ev = server.clone();
    let shared_ev = shared.clone();
    let mut tray_disconnect_pending = false;
    let mut active_player: Option<(
        Arc<strata_win_player::session::PlayerSessionHandle>,
        Option<strata_win_player::session::PlayerUiOwner>,
    )> = None;
    let mut embed_state = strata_win_player::window::WindowEmbedState::default();
    let mut overlay_expanded = false;
    let overlay_timer_active = Arc::new(AtomicBool::new(false));
    let mut instance_guard = _instance_guard;

    event_loop.run(move |event, _event_target, control_flow| {
        let _ = (&tray_icon, &main_webview, &overlay_webview, &instance_guard);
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
            let (tip, label) = format_tray_tooltip(&shared_ev, connected, pending, failed);
            item_disc.set_text(label);
            item_disc.set_enabled(connected && !pending);
            if let Some(ref icon) = tray_icon {
                if let Err(e) = icon.set_tooltip(Some(&tip)) {
                    warn!("Could not update Strata tray status: {e}");
                }
            }
        };
        let stop_player_fn = |active_player: &mut Option<(
            Arc<strata_win_player::session::PlayerSessionHandle>,
            Option<strata_win_player::session::PlayerUiOwner>,
        )>,
                              embed_state: &mut strata_win_player::window::WindowEmbedState,
                              overlay_expanded: &mut bool,
                              timer_flag: &Arc<AtomicBool>| {
            timer_flag.store(false, Ordering::Relaxed);
            *shared_ev.player.lock().unwrap() = None;
            if let Some((session, mut ui_owner)) = active_player.take() {
                if let Some(ref mut owner) = ui_owner {
                    if embed_state.fullscreen {
                        let _ = owner.set_fullscreen(false);
                    }
                }
                session.shutdown_and_join();
                drop(ui_owner);
            }
            embed_state.exit_session();
            *overlay_expanded = false;
            strata_win_player::window::toggle_webview_visibility(overlay_hwnd, false);
            let _ = overlay_webview.set_visible(false);
            let _ = overlay_webview.evaluate_script(
                "window.closePops && closePops(); window.closeDrawer && closeDrawer();",
            );
            strata_win_player::window::toggle_webview_visibility(main_webview_hwnd, true);
            let _ = main_webview.set_visible(true);
            main_window.set_focus();
        };

        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::Resized(_),
                ..
            } if window_id == main_id => {
                if let Some((ref session, Some(ref owner))) = active_player {
                    owner.sync_parent_resize(session);
                }
                if embed_state.bar_visible || embed_state.headless_mode {
                    player_bridge::apply_overlay_bounds(
                        &overlay_webview,
                        overlay_hwnd,
                        main_hwnd,
                        overlay_expanded,
                    );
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
                    "close" => {
                        if active_player.is_some() {
                            stop_player_fn(
                                &mut active_player,
                                &mut embed_state,
                                &mut overlay_expanded,
                                &overlay_timer_active,
                            );
                        }
                        if has_tray && srv_ev.store.state().settings.minimize_to_tray {
                            set_host_visible(false);
                        } else {
                            srv_ev.graceful_shutdown();
                            let _ = instance_guard.take();
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    other if other.starts_with("js_err:") => {
                        error!("UI JS error: {other}");
                    }
                    _ => {}
                },
                AppEvent::OverlayIpc(cmd) => match cmd.as_str() {
                    "overlay_drag" => {
                        if !embed_state.fullscreen {
                            let _ = main_window.drag_window();
                        }
                    }
                    "overlay_touch" => {
                        embed_state.touch_bar(std::time::Instant::now());
                    }
                    "overlay_expand:full" => {
                        overlay_expanded = true;
                        embed_state.set_drawer_open(true, std::time::Instant::now());
                        if embed_state.bar_visible || embed_state.headless_mode {
                            player_bridge::apply_overlay_bounds(
                                &overlay_webview,
                                overlay_hwnd,
                                main_hwnd,
                                true,
                            );
                        }
                    }
                    "overlay_expand:bar" => {
                        overlay_expanded = false;
                        embed_state.set_drawer_open(false, std::time::Instant::now());
                        if embed_state.bar_visible || embed_state.headless_mode {
                            player_bridge::apply_overlay_bounds(
                                &overlay_webview,
                                overlay_hwnd,
                                main_hwnd,
                                false,
                            );
                        }
                    }
                    "overlay_hide" => {
                        overlay_expanded = false;
                        embed_state.set_drawer_open(false, std::time::Instant::now());
                        embed_state.bar_visible = false;
                        strata_win_player::window::toggle_webview_visibility(overlay_hwnd, false);
                        let _ = overlay_webview.set_visible(false);
                        if let Some((_, Some(ref owner))) = active_player {
                            owner.focus_surface();
                        }
                    }
                    _ => {}
                },
                AppEvent::StartPlayer(target) => {
                    stop_player_fn(
                        &mut active_player,
                        &mut embed_state,
                        &mut overlay_expanded,
                        &overlay_timer_active,
                    );
                    let headless = target.is_headless();
                    set_host_visible(true);

                    let theme = srv_ev.store.state().settings.theme;
                    let theme_json = serde_json::to_string(&theme).unwrap_or_else(|_| "\"dark\"".into());
                    let _ = overlay_webview.evaluate_script(&format!(
                        "window.__strataOverlayTheme && window.__strataOverlayTheme({theme_json});"
                    ));

                    let now = std::time::Instant::now();
                    if headless {
                        embed_state.enter_headless();
                        overlay_expanded = true;
                    } else {
                        embed_state.enter_streaming(now);
                        overlay_expanded = true;
                        let _ = main_webview.set_visible(false);
                        strata_win_player::window::toggle_webview_visibility(main_webview_hwnd, false);
                    }

                    let _ = overlay_webview.set_visible(true);
                    strata_win_player::window::toggle_webview_visibility(overlay_hwnd, true);
                    player_bridge::apply_overlay_bounds(
                        &overlay_webview,
                        overlay_hwnd,
                        main_hwnd,
                        overlay_expanded,
                    );

                    let proxy_notify = proxy.clone();
                    let on_notify = Arc::new(move |notif| {
                        let _ = proxy_notify.send_event(AppEvent::PlayerNotify(notif));
                    });
                    match strata_win_player::session::PlayerSessionHandle::start(
                        Some(main_hwnd),
                        *target,
                        on_notify,
                    ) {
                        Ok((session, ui_owner)) => {
                            *shared_ev.player.lock().unwrap() = Some(session.clone());
                            active_player = Some((session, ui_owner));
                            if !headless && !overlay_timer_active.swap(true, Ordering::SeqCst) {
                                let t_flag = overlay_timer_active.clone();
                                let t_proxy = proxy.clone();
                                std::thread::Builder::new()
                                    .name("strata-overlay-timer".into())
                                    .spawn(move || {
                                        while t_flag.load(Ordering::Relaxed) {
                                            std::thread::sleep(Duration::from_millis(160));
                                            if t_proxy.send_event(AppEvent::PollOverlayTimer).is_err() {
                                                break;
                                            }
                                        }
                                    })
                                    .ok();
                            }
                        }
                        Err(e) => {
                            stop_player_fn(
                                &mut active_player,
                                &mut embed_state,
                                &mut overlay_expanded,
                                &overlay_timer_active,
                            );
                            show_error_dialog(&format!("无法建立远程连接：\n\n{e:#}"));
                        }
                    }
                }
                AppEvent::StopPlayer(_reason) => {
                    stop_player_fn(
                        &mut active_player,
                        &mut embed_state,
                        &mut overlay_expanded,
                        &overlay_timer_active,
                    );
                }
                AppEvent::TogglePlayerFullscreen => {
                    if let Some((ref session, Some(ref mut owner))) = active_player {
                        let next_fs = !embed_state.fullscreen;
                        let actual_fs = owner.set_fullscreen(next_fs);
                        embed_state.fullscreen = actual_fs;
                        session.set_fullscreen_state(actual_fs);
                        owner.sync_parent_resize(session);
                        if embed_state.bar_visible {
                            player_bridge::apply_overlay_bounds(
                                &overlay_webview,
                                overlay_hwnd,
                                main_hwnd,
                                overlay_expanded,
                            );
                        }
                    }
                }
                AppEvent::SetPlayerRelativeMouse(rel) => {
                    if let Some((ref session, ref owner_opt)) = active_player {
                        session.set_relative_mouse(rel);
                        if let Some(owner) = owner_opt {
                            owner.set_relative_mouse(rel);
                        }
                    }
                }
                AppEvent::SyncOverlayTheme => {
                    let theme = srv_ev.store.state().settings.theme;
                    let theme_json = serde_json::to_string(&theme).unwrap_or_else(|_| "\"dark\"".into());
                    let _ = overlay_webview.evaluate_script(&format!(
                        "window.__strataOverlayTheme && window.__strataOverlayTheme({theme_json});"
                    ));
                }
                AppEvent::PollOverlayTimer => {
                    if active_player.is_some()
                        && embed_state.poll_auto_hide(std::time::Instant::now())
                    {
                        strata_win_player::window::toggle_webview_visibility(overlay_hwnd, false);
                        let _ = overlay_webview.set_visible(false);
                        if let Some((_, Some(ref owner))) = active_player {
                            owner.focus_surface();
                        }
                    }
                }
                AppEvent::PlayerNotify(notif) => {
                    use strata_win_player::session::PlayerUiNotification;
                    match notif {
                        PlayerUiNotification::StateChanged => {
                            let _ = overlay_webview.evaluate_script(
                                "window.pollState && window.pollState();",
                            );
                        }
                        PlayerUiNotification::RevealBar => {
                            if active_player.is_some() && !embed_state.headless_mode {
                                embed_state.touch_bar(std::time::Instant::now());
                                let _ = overlay_webview.set_visible(true);
                                strata_win_player::window::toggle_webview_visibility(overlay_hwnd, true);
                                player_bridge::apply_overlay_bounds(
                                    &overlay_webview,
                                    overlay_hwnd,
                                    main_hwnd,
                                    overlay_expanded,
                                );
                            }
                        }
                        PlayerUiNotification::HideBar | PlayerUiNotification::EmergencyReleased => {
                            if active_player.is_some() && !embed_state.headless_mode {
                                if matches!(notif, PlayerUiNotification::EmergencyReleased) {
                                    embed_state.touch_bar(std::time::Instant::now());
                                    let _ = overlay_webview.set_visible(true);
                                    strata_win_player::window::toggle_webview_visibility(overlay_hwnd, true);
                                    player_bridge::apply_overlay_bounds(
                                        &overlay_webview,
                                        overlay_hwnd,
                                        main_hwnd,
                                        overlay_expanded,
                                    );
                                } else {
                                    let _ = overlay_webview.evaluate_script(
                                        "window.closePops && closePops(); window.closeDrawer && closeDrawer();",
                                    );
                                    embed_state.bar_visible = false;
                                    embed_state.drawer_open = false;
                                    overlay_expanded = false;
                                    strata_win_player::window::toggle_webview_visibility(overlay_hwnd, false);
                                    let _ = overlay_webview.set_visible(false);
                                    if let Some((_, Some(ref owner))) = active_player {
                                        owner.focus_surface();
                                    }
                                }
                            }
                        }
                        PlayerUiNotification::Disconnected(reason) => {
                            let failed_stay = active_player
                                .as_ref()
                                .is_some_and(|(s, _)| s.snapshot().phase == "failed");
                            if !failed_stay {
                                info!("Player disconnected cleanly: {reason}");
                                stop_player_fn(
                                    &mut active_player,
                                    &mut embed_state,
                                    &mut overlay_expanded,
                                    &overlay_timer_active,
                                );
                            } else {
                                if !embed_state.headless_mode {
                                    overlay_expanded = true;
                                    embed_state.bar_visible = true;
                                    let _ = overlay_webview.set_visible(true);
                                    strata_win_player::window::toggle_webview_visibility(
                                        overlay_hwnd,
                                        true,
                                    );
                                    player_bridge::apply_overlay_bounds(
                                        &overlay_webview,
                                        overlay_hwnd,
                                        main_hwnd,
                                        true,
                                    );
                                }
                                let _ = overlay_webview.evaluate_script(
                                    "window.pollState && window.pollState();",
                                );
                            }
                        }
                    }
                }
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
                    if !tray_disconnect_pending && shared_ev.is_remote_connected() {
                        tray_disconnect_pending = true;
                        update_tray(true, true, false);
                        let dg = shared_ev.device_group.clone();
                        let request_proxy = proxy.clone();
                        std::thread::spawn(move || {
                            let result = dg.disconnect_active_and_confirm(Duration::from_secs(4));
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
                    update_tray(shared_ev.is_remote_connected(), false, !confirmed);
                }
                AppEvent::TrayQuit => {
                    stop_player_fn(
                        &mut active_player,
                        &mut embed_state,
                        &mut overlay_expanded,
                        &overlay_timer_active,
                    );
                    let _ = shared_ev.device_group.disconnect_active_and_confirm(Duration::from_secs(2));
                    srv_ev.graceful_shutdown();
                    let _ = instance_guard.take();
                    *control_flow = ControlFlow::Exit;
                }
                AppEvent::SyncSessionStatus => {
                    let connected = shared_ev.is_remote_connected();
                    update_tray(connected, tray_disconnect_pending, false);
                }
            },
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } if window_id == main_id => {
                if active_player.is_some() {
                    stop_player_fn(
                        &mut active_player,
                        &mut embed_state,
                        &mut overlay_expanded,
                        &overlay_timer_active,
                    );
                }
                if has_tray && srv_ev.store.state().settings.minimize_to_tray {
                    set_host_visible(false);
                } else {
                    let _ = shared_ev.device_group.disconnect_active_and_confirm(Duration::from_secs(2));
                    srv_ev.graceful_shutdown();
                    let _ = instance_guard.take();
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
            lan_watcher: strata_win_player::discovery::LanDiscoveryWatcher::start(
                server.store.state().host_id,
                server.store.state().device_code,
            ),
            player: Mutex::new(None),
            ui_proxy: Mutex::new(None),
            server,
            updater: Arc::new(lumadesk_net::updater::UpdateManager::new()),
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

#[cfg(test)]
mod m3_ui_tests {
    use super::*;

    #[test]
    fn m3_ui_clean_homepage_no_bom_and_player_protocol_routes() {
        // Strict UTF-8 without BOM
        assert!(!UI_HTML.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(!OVERLAY_HTML.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]));

        // Homepage ("我的设备" & "远程协助") must contain ZERO geek jargon (STUN/TURN/指纹/端口)
        let dev_start = UI_HTML.find("id=\"page-devices\"").expect("page-devices missing");
        let assist_start = UI_HTML.find("id=\"page-assist\"").expect("page-assist missing");
        let settings_start = UI_HTML.find("id=\"page-settings\"").expect("page-settings missing");
        let homepage_html = &UI_HTML[dev_start..settings_start];
        for jargon in ["STUN", "TURN", "指纹", "端口"] {
            assert!(
                !homepage_html.contains(jargon),
                "Homepage leaked geek term '{jargon}' between devices/assist ({dev_start}..{assist_start}..{settings_start})"
            );
        }
        // Advanced network settings must host those terms
        let settings_html = &UI_HTML[settings_start..];
        assert!(settings_html.contains("高级网络"));
        assert!(settings_html.contains("TURN"));
        assert!(settings_html.contains("STUN"));
        assert!(settings_html.contains("Cloudflare Worker"));

        // Verify v5 & player custom protocol routes
        let dir = std::env::temp_dir().join(format!("strata-m3-routes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let cfg = dir.join("host.json");
        let store = HostStateStore::load_or_create(&cfg);
        let server = Arc::new(HostServer::new(store));
        let shared = Arc::new(UiShared {
            device_group: device_group::DeviceGroup::new(server.clone()),
            lan_watcher: strata_win_player::discovery::LanDiscoveryWatcher::start(
                server.store.state().host_id,
                server.store.state().device_code,
            ),
            player: Mutex::new(None),
            ui_proxy: Mutex::new(None),
            server,
            updater: Arc::new(lumadesk_net::updater::UpdateManager::new()),
            thumb_bytes: Mutex::new(Vec::new()),
            snapshot: Mutex::new(None),
            firewall_rule_ok: AtomicBool::new(false),
            ipv6_binding_disabled: AtomicBool::new(false),
            window_visible: AtomicBool::new(true),
        });

        let call = |method: &str, uri: &str, body: &[u8]| {
            handle_custom_protocol(
                &shared,
                wry::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Content-Type", "application/json")
                    .body(body.to_vec())
                    .unwrap(),
            )
        };

        assert_eq!(call("GET", "/overlay.html", b"").status().as_u16(), 200);
        let lan = call("GET", "/api/v5/lan-peers", b"");
        assert_eq!(lan.status().as_u16(), 200);
        let lan_json: serde_json::Value = serde_json::from_slice(lan.body()).unwrap();
        assert!(lan_json["peers"].is_array());

        let state = call("GET", "/api/player/state", b"");
        assert_eq!(state.status().as_u16(), 200);
        let st_json: serde_json::Value = serde_json::from_slice(state.body()).unwrap();
        assert_eq!(st_json["connected"], false);

        assert_eq!(call("POST", "/api/player/disconnect", b"{}").status().as_u16(), 409);
        assert_eq!(
            call("POST", "/api/v5/connect", br#"{"mode":"assist","code":"123"}"#)
                .status()
                .as_u16(),
            400
        );

        let upd_resp = handle_custom_protocol(
            &shared,
            wry::http::Request::builder()
                .method("GET")
                .uri("/api/update/status")
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(upd_resp.status().as_u16(), 200);
        let upd_json: serde_json::Value = serde_json::from_slice(upd_resp.body()).unwrap();
        assert_eq!(upd_json["current_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(upd_json["state"], "idle");

        let _ = std::fs::remove_file(cfg);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn v5_0_2_firewall_coverage_temp_assist_qr_and_clean_labels() {
        // 1. Windows Defender Firewall popup (Public profile mask 4, UDP/TCP Inbound + DefaultOutboundAction=Allow) passes
        assert!(evaluate_firewall_profile_coverage(4, 4, 4, 4));
        // Wrong profile (Domain=1 only when Public=4 active) must fail
        assert!(!evaluate_firewall_profile_coverage(4, 1, 4, 4));
        // Mixed Private+Public requires both bits covered
        assert!(!evaluate_firewall_profile_coverage(6, 4, 6, 6));
        assert!(evaluate_firewall_profile_coverage(6, 6, 6, 6));

        // 2. UI homepage places temp assist QR inside #page-assist (not #page-settings) and drops "5G 对撞"
        let assist_start = UI_HTML.find("id=\"page-assist\"").unwrap();
        let settings_start = UI_HTML.find("id=\"page-settings\"").unwrap();
        let qr_pos = UI_HTML.find("id=\"assistQrBox\"").expect("assistQrBox missing");
        assert!(qr_pos > assist_start && qr_pos < settings_start);
        assert!(!UI_HTML.contains("5G 对撞"));
        assert!(!OVERLAY_HTML.contains("5G 对撞"));

        // 3. Even when joined to a Device Space, temp PairingQrPayload sets assist_only: true & group_code: None
        let dir = std::env::temp_dir().join(format!("strata-v502-snap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let cfg = dir.join("host.json");
        let store = HostStateStore::load_or_create(&cfg);
        let server = Arc::new(HostServer::new(store));
        let group = device_group::DeviceGroup::new(server.clone());
        group.ensure_default_group().unwrap();
        let shared = UiShared {
            lan_watcher: strata_win_player::discovery::LanDiscoveryWatcher::start(
                server.store.state().host_id,
                server.store.state().device_code,
            ),
            device_group: group,
            server,
            updater: Arc::new(lumadesk_net::updater::UpdateManager::new()),
            player: Mutex::new(None),
            ui_proxy: Mutex::new(None),
            thumb_bytes: Mutex::new(Vec::new()),
            snapshot: Mutex::new(None),
            firewall_rule_ok: AtomicBool::new(true),
            ipv6_binding_disabled: AtomicBool::new(false),
            window_visible: AtomicBool::new(true),
        };
        let snap = build_snapshot(&shared);
        let payload: PairingQrPayload = serde_json::from_str(&snap.qr_payload_json).unwrap();
        assert!(payload.assist_only);
        assert!(payload.group_code.is_none());
        assert!(payload.group_worker.is_none());

        let _ = std::fs::remove_file(cfg);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn v5_1_0_worker_test_route_and_single_instance_exe_comparison() {
        assert!(exe_paths_match(
            std::path::Path::new(r"C:\Users\Demo\StrataRemote.exe"),
            std::path::Path::new(r"\\?\c:\users\demo\strataremote.exe"),
        ));
        assert!(!exe_paths_match(
            std::path::Path::new(r"C:\Users\Demo\v5.0.5\StrataRemote.exe"),
            std::path::Path::new(r"C:\Users\Demo\v5.1.0\StrataRemote.exe"),
        ));

        let unique_mutex = format!(
            "Local\\Strata_SingleInstance_Test_{}_{}\0",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let mutex_u16: Vec<u16> = unique_mutex.encode_utf16().collect();
        let g1 = SingleInstanceGuard::acquire_named(
            PCWSTR(mutex_u16.as_ptr()),
            w!("Strata_NonExistent_Window_Title_XYZ"),
        )
        .unwrap()
        .expect("first acquire must succeed");
        let g2 = SingleInstanceGuard::acquire_named(
            PCWSTR(mutex_u16.as_ptr()),
            w!("Strata_NonExistent_Window_Title_XYZ"),
        )
        .unwrap();
        assert!(g2.is_none(), "second acquire while held must return None");
        drop(g1);
        let g3 = SingleInstanceGuard::acquire_named(
            PCWSTR(mutex_u16.as_ptr()),
            w!("Strata_NonExistent_Window_Title_XYZ"),
        )
        .unwrap();
        assert!(g3.is_some(), "re-acquire after drop must succeed");

        let dir = std::env::temp_dir().join(format!("strata-v510-worker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let cfg = dir.join("host.json");
        let store = HostStateStore::load_or_create(&cfg);
        let server = Arc::new(HostServer::new(store));
        let shared = Arc::new(UiShared {
            device_group: device_group::DeviceGroup::new(server.clone()),
            lan_watcher: strata_win_player::discovery::LanDiscoveryWatcher::start(
                server.store.state().host_id,
                server.store.state().device_code,
            ),
            player: Mutex::new(None),
            ui_proxy: Mutex::new(None),
            server,
            updater: Arc::new(lumadesk_net::updater::UpdateManager::new()),
            thumb_bytes: Mutex::new(Vec::new()),
            snapshot: Mutex::new(None),
            firewall_rule_ok: AtomicBool::new(false),
            ipv6_binding_disabled: AtomicBool::new(false),
            window_visible: AtomicBool::new(true),
        });

        let bad_resp = handle_custom_protocol(
            &shared,
            wry::http::Request::builder()
                .method("POST")
                .uri("/api/worker-test")
                .header("Content-Type", "application/json")
                .body(br#"{"worker":"http://demo.workers.dev"}"#.to_vec())
                .unwrap(),
        );
        assert_eq!(bad_resp.status().as_u16(), 200);
        let bad_json: serde_json::Value = serde_json::from_slice(bad_resp.body()).unwrap();
        assert_eq!(bad_json["ok"], false);
        assert_eq!(bad_json["mode"], "custom_worker");
        assert!(bad_json["rtt_ms"].is_null());
        assert!(bad_json["message"]
            .as_str()
            .unwrap()
            .contains("国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名"));

        let upd_resp = handle_custom_protocol(
            &shared,
            wry::http::Request::builder()
                .method("GET")
                .uri("/api/update/status")
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(upd_resp.status().as_u16(), 200);
        let upd_json: serde_json::Value = serde_json::from_slice(upd_resp.body()).unwrap();
        assert_eq!(upd_json["current_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(upd_json["state"], "idle");

        let _ = std::fs::remove_file(cfg);
        let _ = std::fs::remove_dir(dir);
    }
}
