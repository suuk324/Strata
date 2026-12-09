//! Bridge between `lumadesk-host` UI/custom-protocol handlers and `strata-win-player`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, ensure, Context, Result};
use base64::Engine as _;
use lumadesk_net::dpapi::unprotect_bytes_b64;
use lumadesk_net::state::HostSettings;
use lumadesk_proto::signaling::sanitize_worker_url;
use serde::Deserialize;
use serde_json::{json, Value};
use strata_core::v5::signal::{StreamMode, StreamProfile};
use strata_win_player::session::{ConnectTarget, PlayerSessionHandle, TurnConfig, TurnNodeSpec};
use strata_win_player::window::resolve_webview_hwnd_from_parent;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn, HRGN};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};
use wry::WebView;

use crate::{AppEvent, UiShared};

pub fn handle_v5_connect(shared: &Arc<UiShared>, body: &[u8]) -> Result<Value> {
    #[derive(Deserialize)]
    struct Req {
        mode: String, // "group" | "lan" | "assist" | "manual"
        #[serde(default)]
        device_id: String,
        #[serde(default)]
        host_id: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        pin: String,
        #[serde(default)]
        endpoint: String,
        #[serde(default)]
        pubkey_b64: String,
        #[serde(default)]
        peer_name: String,
        #[serde(default)]
        headless: bool,
        #[serde(default)]
        allow_relay: Option<bool>,
    }

    let req: Req = serde_json::from_slice(body)?;
    let st = shared.server.store.state();
    let settings = &st.settings;
    let profile = build_stream_profile(settings, req.headless);
    let turn = Some(build_turn_config(shared, settings));
    let identity = shared.server.store.identity().clone();
    let lan_peers = shared.lan_watcher.snapshot();

    let target = match req.mode.as_str() {
        "group" => {
            ensure!(!req.device_id.trim().is_empty(), "缺少目标设备 ID");
            let (secret_code, worker_url, local_device_id, peer_device_id, peer_name, peer_pubkey) =
                shared.device_group.group_peer_connect_info(&req.device_id)?;
            let lan_addr = lan_peers
                .iter()
                .find(|p| p.host_id == peer_device_id || (!p.pubkey_b64.is_empty() && base64::engine::general_purpose::STANDARD.decode(&p.pubkey_b64).ok().as_deref() == Some(peer_pubkey.as_slice())))
                .map(|p| p.addr);
            ConnectTarget::GroupDevice {
                secret_code,
                worker_url,
                local_device_id,
                peer_device_id,
                peer_name,
                peer_pubkey,
                lan_addr,
                headless: req.headless,
                allow_relay: req.allow_relay.unwrap_or(settings.turn_mode != "off"),
                turn,
                identity,
                profile,
            }
        }
        "lan" => {
            let peer = lan_peers
                .into_iter()
                .find(|p| {
                    (!req.host_id.is_empty() && p.host_id == req.host_id)
                        || (!req.endpoint.is_empty() && p.endpoint == req.endpoint)
                })
                .context("未在局域网列表找到该设备，请刷新后重试")?;
            let pubkey_bytes: Option<[u8; 32]> = base64::engine::general_purpose::STANDARD
                .decode(&peer.pubkey_b64)
                .ok()
                .and_then(|v| v.try_into().ok());
            let clean_pin: String = req.pin.chars().filter(|c| c.is_ascii_digit()).collect();
            let group_secret_code = shared
                .device_group
                .group_secret_and_worker()
                .map(|(c, _)| c)
                .filter(|_| !req.device_id.is_empty());
            ensure!(
                group_secret_code.is_some() || clean_pin.len() == 6,
                "请输入被控端屏幕显示的一次性 6 位 PIN"
            );
            ConnectTarget::ManualDirect {
                endpoint: peer.endpoint,
                device_code: if peer.device_code.is_empty() {
                    peer.host_id.clone()
                } else {
                    peer.device_code
                },
                pin: clean_pin,
                peer_name: peer.name,
                expected_pubkey: pubkey_bytes,
                group_secret_code,
                local_device_id: st.host_id,
                headless: req.headless,
                identity,
                profile,
            }
        }
        "assist" => {
            let code: String = req.code.chars().filter(|c| c.is_ascii_digit()).collect();
            let pin: String = req.pin.chars().filter(|c| c.is_ascii_digit()).collect();
            ensure!(code.len() == 9, "请输入完整的 9 位设备连接码");
            ensure!(pin.len() == 6, "请输入 6 位一次性安全验证码");
            let worker_url = shared
                .device_group
                .group_secret_and_worker()
                .map(|(_, w)| sanitize_worker_url(&w))
                .filter(|w| !w.is_empty())
                .unwrap_or_default();
            ConnectTarget::Assist {
                device_code: code,
                pin,
                worker_url,
                signaling_mode: settings.signaling_mode.clone(),
                custom_signaling_url: settings.custom_signaling_url.clone(),
                require_direct: settings.turn_mode == "off" && req.allow_relay == Some(false),
                headless: req.headless,
                turn,
                identity,
                profile,
            }
        }
        "manual" => {
            let endpoint = req.endpoint.trim().to_string();
            ensure!(!endpoint.is_empty(), "请输入目标 IP 或域名地址");
            let code: String = req.code.chars().filter(|c| c.is_ascii_digit()).collect();
            let pin: String = req.pin.chars().filter(|c| c.is_ascii_digit()).collect();
            let matched_lan = lan_peers
                .into_iter()
                .find(|p| p.endpoint == endpoint || p.addr.ip().to_string() == endpoint);
            let pubkey_bytes: Option<[u8; 32]> = if !req.pubkey_b64.trim().is_empty() {
                base64::engine::general_purpose::STANDARD
                    .decode(req.pubkey_b64.trim())
                    .ok()
                    .and_then(|v| v.try_into().ok())
            } else {
                matched_lan.as_ref().and_then(|p| {
                    base64::engine::general_purpose::STANDARD
                        .decode(&p.pubkey_b64)
                        .ok()
                        .and_then(|v| v.try_into().ok())
                })
            };
            let device_code = if !code.is_empty() {
                code
            } else if let Some(m) = matched_lan.as_ref() {
                if m.device_code.is_empty() { m.host_id.clone() } else { m.device_code.clone() }
            } else {
                String::new()
            };
            let group_secret_code = shared.device_group.group_secret_and_worker().map(|(c, _)| c)
                .filter(|_| !req.pubkey_b64.trim().is_empty() && pin.is_empty());
            ensure!(
                group_secret_code.is_some() || pin.len() == 6,
                "请输入一次性 6 位验证码（PIN）"
            );
            ConnectTarget::ManualDirect {
                endpoint: endpoint.clone(),
                device_code,
                pin,
                peer_name: if req.peer_name.trim().is_empty() {
                    matched_lan.map_or(endpoint, |m| m.name)
                } else {
                    req.peer_name.trim().to_string()
                },
                expected_pubkey: pubkey_bytes,
                group_secret_code,
                local_device_id: st.host_id,
                headless: req.headless,
                identity,
                profile,
            }
        }
        other => anyhow::bail!("不支持的连接模式: {other}"),
    };

    let proxy_guard = shared.ui_proxy.lock().unwrap();
    let proxy = proxy_guard
        .as_ref()
        .context("主界面未就绪，请稍候重试")?;
    proxy
        .send_event(AppEvent::StartPlayer(Box::new(target)))
        .map_err(|_| anyhow!("主窗口事件循环已退出"))?;
    Ok(json!({"ok": true}))
}

pub fn handle_player_api(
    shared: &Arc<UiShared>,
    method: &str,
    path: &str,
    body: &[u8],
) -> wry::http::Response<Cow<'static, [u8]>> {
    let json_resp = |status: u16, val: Value| {
        wry::http::Response::builder()
            .status(status)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Access-Control-Allow-Origin", "*")
            .header("Cache-Control", "no-store")
            .body(Cow::Owned(serde_json::to_vec(&val).unwrap()))
            .unwrap()
    };

    let session_opt: Option<Arc<PlayerSessionHandle>> = shared.player.lock().unwrap().clone();

    if method == "GET" && path == "/api/player/state" {
        return match session_opt {
            Some(s) => json_resp(200, serde_json::to_value(s.snapshot()).unwrap_or_default()),
            None => json_resp(
                200,
                json!({"connected": false, "connecting": false, "phase": "idle"}),
            ),
        };
    }

    let Some(session) = session_opt else {
        return json_resp(409, json!({"ok": false, "error": "当前无活跃远程控制会话"}));
    };

    match (method, path) {
        ("POST", "/api/player/control") => match serde_json::from_slice::<Value>(body) {
            Ok(v) => {
                session.send_control(v);
                json_resp(200, json!({"ok": true}))
            }
            Err(e) => json_resp(400, json!({"ok": false, "error": e.to_string()})),
        },
        ("POST", "/api/player/scene") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let preset = v.get("preset").and_then(|p| p.as_str()).unwrap_or("balanced");
            session.apply_scene_preset(preset);
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/mic") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let enabled = v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(false);
            session.set_mic_enabled(enabled);
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/local-mute") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let muted = v.get("muted").and_then(|b| b.as_bool()).unwrap_or(false);
            session.set_local_audio_muted(muted);
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/relative-mouse") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let enabled = v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(false);
            if let Some(proxy) = shared.ui_proxy.lock().unwrap().as_ref() {
                let _ = proxy.send_event(AppEvent::SetPlayerRelativeMouse(enabled));
            } else {
                session.set_relative_mouse(enabled);
            }
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/hud") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let enabled = v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(false);
            session.set_hud_enabled(enabled);
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/fullscreen") => {
            if let Some(proxy) = shared.ui_proxy.lock().unwrap().as_ref() {
                let _ = proxy.send_event(AppEvent::TogglePlayerFullscreen);
            }
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/pick-upload") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let target_dir = v
                .get("target_dir")
                .and_then(|s| s.as_str())
                .map(|s| s.to_string());
            if let Some(local_path) = pick_local_upload_file() {
                session.upload_file(local_path, target_dir);
                json_resp(200, json!({"ok": true}))
            } else {
                json_resp(200, json!({"ok": false, "cancelled": true}))
            }
        }
        ("POST", "/api/player/download-file") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let Some(remote_path) = v.get("remote_path").and_then(|s| s.as_str()) else {
                return json_resp(400, json!({"ok": false, "error": "缺少远端文件路径"}));
            };
            let raw_name = v
                .get("file_name")
                .and_then(|s| s.as_str())
                .unwrap_or("download.bin");
            let safe_name = Path::new(raw_name)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download.bin".into());
            let safe_name = match lumadesk_net::file_transfer::sanitize_filename(&safe_name) {
                Ok(name) => name,
                Err(error) => return json_resp(400, json!({"ok": false, "error": error.to_string()})),
            };
            let save_dir = PathBuf::from(shared.server.store.state().settings.file_save_dir);
            let _ = std::fs::create_dir_all(&save_dir);
            let save_path = save_dir.join(safe_name);
            session.download_file(remote_path.to_string(), save_path);
            json_resp(200, json!({"ok": true}))
        }
        ("POST", "/api/player/disconnect") => {
            session.disconnect();
            if let Some(proxy) = shared.ui_proxy.lock().unwrap().as_ref() {
                let _ = proxy.send_event(AppEvent::StopPlayer("已断开远程控制".into()));
            }
            json_resp(200, json!({"ok": true}))
        }
        _ => json_resp(404, json!({"ok": false, "error": "未知播放器接口"})),
    }
}

pub fn apply_overlay_bounds(
    overlay_webview: &WebView,
    overlay_hwnd: HWND,
    parent_hwnd: HWND,
    expanded: bool,
) {
    let mut rc = windows::Win32::Foundation::RECT::default();
    unsafe {
        let _ = GetClientRect(parent_hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(360);
    let ch = (rc.bottom - rc.top).max(200);

    let (x, y, w, h) = if expanded {
        (0, 0, cw, ch)
    } else {
        let bar_w = (cw - 24).min(920).max(340);
        let bar_h = 56;
        let bar_x = (cw - bar_w) / 2;
        (bar_x, 6, bar_w, bar_h)
    };

    let _ = overlay_webview.set_bounds(wry::Rect {
        position: wry::dpi::PhysicalPosition::new(x, y).into(),
        size: wry::dpi::PhysicalSize::new(w as u32, h as u32).into(),
    });
    if !overlay_hwnd.0.is_null() {
        unsafe {
            if expanded {
                let _ = SetWindowRgn(overlay_hwnd, HRGN::default(), true);
            } else {
                let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, 28, 28);
                if SetWindowRgn(overlay_hwnd, rgn, true) == 0 {
                    // System owns HRGN only on success.
                }
            }
            let _ = SetWindowPos(
                overlay_hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn resolve_main_and_overlay_hwnds(
    parent_hwnd: HWND,
    main_wv: &WebView,
    overlay_wv: &WebView,
) -> (HWND, HWND) {
    use wry::WebViewExtWindows;
    let mut m = HWND::default();
    let m = if unsafe { main_wv.controller().ParentWindow(&mut m) }.is_ok() && !m.0.is_null() {
        m
    } else {
        resolve_webview_hwnd_from_parent(parent_hwnd).unwrap_or_default()
    };
    let mut o = HWND::default();
    let _ = unsafe { overlay_wv.controller().ParentWindow(&mut o) };
    (m, o)
}

fn pick_local_upload_file() -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        struct ComUninit;
        impl Drop for ComUninit {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _guard = ComUninit;

        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST);
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        if pwstr.0.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, len));
        CoTaskMemFree(Some(pwstr.0.cast()));
        Some(PathBuf::from(s))
    }
}

fn build_stream_profile(settings: &HostSettings, headless: bool) -> StreamProfile {
    let (w, h, bitrate) = match settings.quality_preset.as_str() {
        "fluent" => (1280, 720, 6_000),
        "hd" => (1920, 1080, 14_000),
        "uhd" | "sharp" => (2560, 1440, 22_000),
        "bluray" | "lossless" => (3840, 2160, 38_000),
        "original" => (3840, 2160, settings.default_bitrate_kbps.max(45_000)),
        _ => (1920, 1080, 14_000),
    };
    StreamProfile {
        codec: settings.default_codec.clone(),
        width: w,
        height: h,
        fps: settings.max_fps.clamp(15, 240) as u16,
        bitrate_kbps: bitrate,
        hdr: settings.hdr_enabled && !headless,
        true_color_444: settings.true_color_444 && !headless && !settings.hdr_enabled,
        full_range_sdr: settings.full_range_sdr,
        audio_enabled: settings.audio_enabled && !headless,
        hardware_cursor: settings.hardware_cursor,
        scene_preset: settings.quality_preset.clone(),
        mode: if headless {
            StreamMode::Headless
        } else {
            StreamMode::Stream
        },
    }
}

fn build_turn_config(shared: &UiShared, cfg: &HostSettings) -> TurnConfig {
    let dec = |enc: &str| -> String {
        unprotect_bytes_b64(enc)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default()
    };

    let custom = if matches!(cfg.turn_mode.as_str(), "custom" | "auto" | "cloudflare")
        && !cfg.turn_username.trim().is_empty()
    {
        let cred = dec(&cfg.turn_credential_dpapi_b64);
        lumadesk_net::turn::parse_turn_udp_host_port(&cfg.turn_server_url)
            .ok()
            .filter(|_| !cred.is_empty())
            .map(|(host, port)| TurnNodeSpec {
                host,
                udp_port: port,
                tcp_port: port,
                tls_port: 443,
                username: cfg.turn_username.clone(),
                credential: cred,
            })
    } else {
        None
    };

    let cloudflare = if cfg.turn_mode != "off" {
        shared.server.turn_mgr.active_ice_credentials().map(|ice| TurnNodeSpec {
            host: "turn.cloudflare.com".into(),
            udp_port: 3478,
            tcp_port: 3478,
            tls_port: 443,
            username: ice.username,
            credential: ice.credential,
        })
    } else {
        None
    };

    TurnConfig {
        custom,
        cloudflare,
        prefer_relay: cfg.turn_mode == "custom" || cfg.turn_mode == "cloudflare",
    }
}
