mod directory;
mod session_runner;
#[cfg(test)]
mod tests;

use directory::{build_client_card_ciphertext, DeviceDirectory, LanPeerInput};
use lumadesk_proto::crypto::HostIdentity;
use lumadesk_proto::media::decode_input_batch;
use lumadesk_proto::signaling::sanitize_worker_url;
use serde::Deserialize;
use serde_json::{json, Value};
use session_runner::{
    decode_identity_from_b64, parse_input_json, run_network_diagnostics, run_v5_session,
    CallbackSink, ConnectOptions, FfiCallbacks, GroupContextSnapshot, SessionCommand,
    EVENT_DEVICES, EVENT_HUB_STATUS, EVENT_STATE, EVENT_WORKER_TEST,
};
pub use session_runner::EVENT_GAMEPAD_HAPTICS;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use strata_core::group::GroupSecret;
use strata_core::hub::{GroupHubClient, HubCommand, HubEvent, Role as HubRole};
use strata_core::v5::session::ReliableStream;
use tokio::runtime::Runtime;
use tokio::sync::{broadcast, mpsc};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(4)
            .thread_name("strata-ffi")
            .build()
            .expect("failed to build strata-ffi tokio runtime")
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub event: Option<extern "C" fn(*mut c_void, u32, *const u8, usize)>,
    pub video: Option<extern "C" fn(*mut c_void, *const u8, usize, u32, u8, u64, u32, u32)>,
    pub audio: Option<extern "C" fn(*mut c_void, *const u8, usize)>,
}

impl From<Callbacks> for FfiCallbacks {
    fn from(cb: Callbacks) -> Self {
        Self {
            event: cb.event,
            video: cb.video,
            audio: cb.audio,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
struct GroupStartConfig {
    #[serde(default, alias = "code")]
    group_code: String,
    #[serde(default, alias = "worker_url")]
    worker: String,
    #[serde(default, alias = "mqtt_url")]
    mqtt: String,
    #[serde(default, alias = "local_device_id")]
    device_id: String,
    #[serde(default, alias = "host_name")]
    name: String,
    #[serde(default)]
    os: String,
    #[serde(default, alias = "identity_seed_b64")]
    ed25519_seed_b64: String,
}

pub struct StrataGroupHandle {
    group_code: String,
    worker_url: String,
    mqtt_url: String,
    local_device_id: String,
    identity: HostIdentity,
    directory: Arc<Mutex<DeviceDirectory>>,
    cmd_tx: Option<mpsc::Sender<HubCommand>>,
    signal_tx: Option<broadcast::Sender<HubEvent>>,
    task: Option<tokio::task::JoinHandle<()>>,
    sink: CallbackSink,
    alive: Arc<AtomicBool>,
}

impl Drop for StrataGroupHandle {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

pub struct StrataRtcHandle {
    cmd_tx: mpsc::Sender<SessionCommand>,
    task: Option<tokio::task::JoinHandle<()>>,
    alive: Arc<AtomicBool>,
}

impl Drop for StrataRtcHandle {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.cmd_tx.try_send(SessionCommand::Disconnect);
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

fn select_reliable_stream(json_bytes: &[u8]) -> ReliableStream {
    if let Ok(val) = serde_json::from_slice::<Value>(json_bytes) {
        let msg_type = val.get("type").and_then(Value::as_str).unwrap_or_default();
        if matches!(
            msg_type,
            "image_clipboard" | "thumbnail" | "thumbnail_req" | "thumbnail_resp"
        ) || msg_type.starts_with("file_")
        {
            return ReliableStream::Bulk;
        }
    }
    ReliableStream::Control
}

fn emit_directory_snapshot(dir: &Mutex<DeviceDirectory>, sink: &CallbackSink) {
    let Ok(guard) = dir.lock() else {
        return;
    };
    let snap = guard.snapshot();
    if let Ok(bytes) = serde_json::to_vec(&snap) {
        sink.emit_event(EVENT_DEVICES, &bytes);
    }
}

fn normalize_worker_display(worker: &str) -> String {
    worker.trim().trim_end_matches('/').to_string()
}

fn emit_hub_status(sink: &CallbackSink, state: &str, worker: &str, detail: Option<&str>) {
    let mode = if worker.is_empty() {
        "emqx_default"
    } else {
        "custom_worker"
    };
    sink.emit_json(
        EVENT_HUB_STATUS,
        &json!({
            "state": state,
            "mode": mode,
            "worker": worker,
            "detail": detail,
        }),
    );
}

fn build_group_context(
    group: *mut StrataGroupHandle,
    opts: &ConnectOptions,
) -> GroupContextSnapshot {
    if group.is_null() {
        return GroupContextSnapshot::default();
    }
    let handle = unsafe { &*group };
    let (pinned_peer, offline) = handle
        .directory
        .lock()
        .ok()
        .map(|d| d.resolve_peer(opts.peer_id.trim()))
        .unwrap_or((None, None));
    GroupContextSnapshot {
        group_code: handle.group_code.clone(),
        worker_url: handle.worker_url.clone(),
        mqtt_url: handle.mqtt_url.clone(),
        local_device_id: handle.local_device_id.clone(),
        identity: Some(handle.identity.clone()),
        pinned_peer,
        offline,
        hub_cmd_tx: handle.cmd_tx.clone(),
        hub_signal_tx: handle.signal_tx.clone(),
    }
}

fn spawn_session_with_options(
    group: *mut StrataGroupHandle,
    opts: ConnectOptions,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let alive = Arc::new(AtomicBool::new(true));
    let sink = CallbackSink::new(callbacks.into(), ctx, alive.clone());
    let group_ctx = build_group_context(group, &opts);
    let (cmd_tx, cmd_rx) = mpsc::channel(256);

    let initial_state = match opts.mode.to_ascii_lowercase().as_str() {
        "lan" | "usb" | "manual_ip" => "connecting_lan",
        "assist" => "punching_5g",
        _ => "connecting_p2p",
    };
    sink.emit_json(
        EVENT_STATE,
        &json!({
            "state": initial_state,
            "mode": if opts.stream_mode.eq_ignore_ascii_case("headless") { "headless" } else { "stream" },
        }),
    );

    let task = runtime().spawn(run_v5_session(opts, group_ctx, cmd_rx, sink));
    Box::into_raw(Box::new(StrataRtcHandle {
        cmd_tx,
        task: Some(task),
        alive,
    }))
}

#[no_mangle]
pub extern "C" fn strata_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

#[no_mangle]
pub extern "C" fn strata_group_generate_code() -> *mut c_char {
    let secret = GroupSecret::generate();
    CString::new(secret.code().as_str())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn strata_group_validate_code(code: *const c_char) -> bool {
    let Some(code_str) = cstr_to_str(code) else {
        return false;
    };
    GroupSecret::from_code(code_str.trim()).is_ok()
}

#[no_mangle]
pub extern "C" fn strata_group_start(
    config_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataGroupHandle {
    let cfg: GroupStartConfig = cstr_to_str(config_json)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    let identity = decode_identity_from_b64(&cfg.ed25519_seed_b64);
    let local_device_id = if cfg.device_id.trim().is_empty() {
        format!("dev-{}", identity.fingerprint())
    } else {
        cfg.device_id.trim().to_string()
    };
    let device_name = if cfg.name.trim().is_empty() {
        "Strata Device".to_string()
    } else {
        cfg.name.trim().to_string()
    };
    let os_name = if cfg.os.trim().is_empty() {
        "iOS".to_string()
    } else {
        cfg.os.trim().to_string()
    };

    let alive = Arc::new(AtomicBool::new(true));
    let sink = CallbackSink::new(callbacks.into(), ctx, alive.clone());

    let group_code = cfg.group_code.trim().to_string();
    let directory = Arc::new(Mutex::new(DeviceDirectory::new(
        local_device_id.clone(),
        (!group_code.is_empty())
            .then(|| GroupSecret::from_code(&group_code).ok())
            .flatten(),
    )));

    let sanitized_worker = sanitize_worker_url(&cfg.worker);
    let normalized_worker = normalize_worker_display(&sanitized_worker);
    let mut cmd_tx_opt = None;
    let mut signal_tx_opt = None;
    let mut task_opt = None;

    if let Some(secret) = (!group_code.is_empty())
        .then(|| GroupSecret::from_code(&group_code).ok())
        .flatten()
    {
        // Pass "" (free built-in EMQX CN E2EE broker) when no custom Worker URL is configured.
        // Never pass a `/mqtt` URL to `GroupHubClient::new` (it rejects non-`/` paths).
        match GroupHubClient::new(
            &sanitized_worker,
            &secret.room_id(),
            &local_device_id,
            HubRole::Client,
        ) {
            Ok(hub) => {
                emit_hub_status(&sink, "connecting", &normalized_worker, None);
                let (cmd_tx, cmd_rx) = mpsc::channel(64);
                let (ev_tx, mut ev_rx) = mpsc::channel(128);
                let (signal_tx, _) = broadcast::channel(64);
                if let Ok(ciphertext) = build_client_card_ciphertext(
                    &secret,
                    &local_device_id,
                    &device_name,
                    &os_name,
                    &identity,
                ) {
                    let _ = cmd_tx.try_send(HubCommand::UpsertCard { ciphertext });
                }
                let dir_ev = directory.clone();
                let sink_ev = sink.clone();
                let worker_ev = normalized_worker.clone();
                let cmd_tx_clone = cmd_tx.clone();
                let signal_tx_ev = signal_tx.clone();
                let join = runtime().spawn(async move {
                    let hub_driver = tokio::spawn(async move {
                        let _ = hub.run(cmd_rx, ev_tx).await;
                    });
                    let _guard = cmd_tx_clone;
                    while let Some(ev) = ev_rx.recv().await {
                        match ev {
                            HubEvent::Connected => {
                                emit_hub_status(&sink_ev, "connected", &worker_ev, None);
                            }
                            HubEvent::ConnectError { detail } => {
                                emit_hub_status(&sink_ev, "error", &worker_ev, Some(&detail));
                            }
                            HubEvent::Cards { cards } => {
                                if let Ok(mut guard) = dir_ev.lock() {
                                    guard.replace_group_cards(cards);
                                }
                                emit_directory_snapshot(&dir_ev, &sink_ev);
                                emit_hub_status(&sink_ev, "connected", &worker_ev, None);
                            }
                            HubEvent::CardUpdated(card) => {
                                if let Ok(mut guard) = dir_ev.lock() {
                                    guard.upsert_group_card(card);
                                }
                                emit_directory_snapshot(&dir_ev, &sink_ev);
                            }
                            HubEvent::CardRemoved { device_id } => {
                                if let Ok(mut guard) = dir_ev.lock() {
                                    guard.remove_group_card(&device_id);
                                }
                                emit_directory_snapshot(&dir_ev, &sink_ev);
                            }
                            HubEvent::Presence { device_id, online } => {
                                let changed = dir_ev
                                    .lock()
                                    .ok()
                                    .is_some_and(|mut guard| guard.set_group_presence(&device_id, online));
                                if changed {
                                    emit_directory_snapshot(&dir_ev, &sink_ev);
                                }
                            }
                            HubEvent::Disconnected => {
                                let changed = dir_ev
                                    .lock()
                                    .ok()
                                    .is_some_and(|mut guard| guard.mark_all_group_offline());
                                if changed {
                                    emit_directory_snapshot(&dir_ev, &sink_ev);
                                }
                                emit_hub_status(
                                    &sink_ev,
                                    "disconnected",
                                    &worker_ev,
                                    Some("信令连接已断开，正在重连"),
                                );
                                let _ = signal_tx_ev.send(HubEvent::Disconnected);
                            }
                            ev @ HubEvent::RtcSignal { .. } => {
                                let _ = signal_tx_ev.send(ev);
                            }
                        }
                    }
                    hub_driver.abort();
                });
                cmd_tx_opt = Some(cmd_tx);
                signal_tx_opt = Some(signal_tx);
                task_opt = Some(join);
            }
            Err(err) => {
                emit_hub_status(
                    &sink,
                    "error",
                    &normalized_worker,
                    Some(&format!("Worker 地址格式无效：{err}")),
                );
            }
        }
    }

    emit_directory_snapshot(&directory, &sink);

    Box::into_raw(Box::new(StrataGroupHandle {
        group_code,
        worker_url: sanitized_worker,
        mqtt_url: cfg.mqtt.trim().to_string(),
        local_device_id,
        identity,
        directory,
        cmd_tx: cmd_tx_opt,
        signal_tx: signal_tx_opt,
        task: task_opt,
        sink,
        alive,
    }))
}

#[no_mangle]
pub extern "C" fn strata_group_remove_card(
    handle: *mut StrataGroupHandle,
    target_device_id: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let group = unsafe { &*handle };
    let target = cstr_to_str(target_device_id).unwrap_or("").trim().to_string();
    let Some(tx) = &group.cmd_tx else {
        return false;
    };
    let cmd = if target.is_empty() || target == group.local_device_id {
        HubCommand::RemoveCard
    } else {
        if let Ok(mut guard) = group.directory.lock() {
            guard.remove_group_card(&target);
        }
        emit_directory_snapshot(&group.directory, &group.sink);
        HubCommand::RemoveCardTarget { device_id: target }
    };
    tx.try_send(cmd).is_ok()
}

#[no_mangle]
pub extern "C" fn strata_group_inject_lan_peer(
    handle: *mut StrataGroupHandle,
    peer_json: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let Some(raw) = cstr_to_str(peer_json) else {
        return false;
    };
    let Ok(peer) = serde_json::from_str::<LanPeerInput>(raw) else {
        return false;
    };
    let group = unsafe { &*handle };
    let inserted = group
        .directory
        .lock()
        .ok()
        .is_some_and(|mut d| d.inject_lan_peer(peer));
    if inserted {
        emit_directory_snapshot(&group.directory, &group.sink);
    }
    inserted
}

#[no_mangle]
pub extern "C" fn strata_group_remove_lan_peer(
    handle: *mut StrataGroupHandle,
    device_id: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let Some(id) = cstr_to_str(device_id) else {
        return false;
    };
    let group = unsafe { &*handle };
    let removed = group
        .directory
        .lock()
        .ok()
        .is_some_and(|mut d| d.remove_lan_peer(id.trim()));
    if removed {
        emit_directory_snapshot(&group.directory, &group.sink);
    }
    removed
}

#[no_mangle]
pub extern "C" fn strata_group_diagnose_network(
    handle: *mut StrataGroupHandle,
    turn_json: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let group = unsafe { &*handle };
    let sink = group.sink.clone();
    let turn_owned = cstr_to_str(turn_json).map(str::to_string);
    runtime().spawn(async move {
        run_network_diagnostics(turn_owned.as_deref(), sink).await;
    });
    true
}

#[no_mangle]
pub extern "C" fn strata_diag_run(
    turn_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> bool {
    spawn_network_diagnostics(
        cstr_to_str(turn_json).map(str::to_string),
        callbacks,
        ctx as usize,
        (),
    );
    true
}

#[no_mangle]
pub extern "C" fn strata_test_worker(
    worker_url: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> bool {
    let raw = if worker_url.is_null() {
        String::new()
    } else {
        let Some(s) = cstr_to_str(worker_url) else {
            return false;
        };
        s.to_string()
    };
    let alive = Arc::new(AtomicBool::new(true));
    let sink = CallbackSink::new(callbacks.into(), ctx, alive);
    runtime().spawn(async move {
        let result = strata_core::hub::probe_worker_connectivity(&raw).await;
        if let Ok(val) = serde_json::to_value(&result) {
            sink.emit_json(EVENT_WORKER_TEST, &val);
        }
    });
    true
}

/// Runs diagnostics and keeps the caller's resource guard alive until the task exits.
pub fn spawn_network_diagnostics<T: Send + 'static>(
    turn_config: Option<String>,
    callbacks: Callbacks,
    context: usize,
    guard: T,
) {
    let alive = Arc::new(AtomicBool::new(true));
    let sink = CallbackSink::new(callbacks.into(), context as *mut c_void, alive);
    runtime().spawn(async move {
        let _guard = guard;
        run_network_diagnostics(turn_config.as_deref(), sink).await;
    });
}

#[no_mangle]
pub extern "C" fn strata_group_destroy(handle: *mut StrataGroupHandle) {
    if !handle.is_null() {
        unsafe {
            drop(Box::from_raw(handle));
        }
    }
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect(
    group: *mut StrataGroupHandle,
    peer_id: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    strata_rtc_connect_with_codec(group, peer_id, c"hevc".as_ptr(), callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect_with_codec(
    group: *mut StrataGroupHandle,
    peer_id: *const c_char,
    codec: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let Some(peer) = cstr_to_str(peer_id) else {
        return std::ptr::null_mut();
    };
    let codec_str = cstr_to_str(codec).unwrap_or("hevc").to_string();
    let opts = ConnectOptions {
        mode: "auto".into(),
        stream_mode: "stream".into(),
        peer_id: peer.trim().to_string(),
        codec: codec_str,
        ..ConnectOptions::default()
    };
    spawn_session_with_options(group, opts, callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect_v5(
    group: *mut StrataGroupHandle,
    options_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let Some(raw) = cstr_to_str(options_json) else {
        return std::ptr::null_mut();
    };
    let Ok(opts) = serde_json::from_str::<ConnectOptions>(raw) else {
        return std::ptr::null_mut();
    };
    spawn_session_with_options(group, opts, callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect_assist(
    options_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let Some(raw) = cstr_to_str(options_json) else {
        return std::ptr::null_mut();
    };
    let Ok(mut opts) = serde_json::from_str::<ConnectOptions>(raw) else {
        return std::ptr::null_mut();
    };
    opts.mode = "assist".into();
    spawn_session_with_options(std::ptr::null_mut(), opts, callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect_manual(
    group: *mut StrataGroupHandle,
    options_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let Some(raw) = cstr_to_str(options_json) else {
        return std::ptr::null_mut();
    };
    let Ok(mut opts) = serde_json::from_str::<ConnectOptions>(raw) else {
        return std::ptr::null_mut();
    };
    opts.mode = "manual_ip".into();
    spawn_session_with_options(group, opts, callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_connect_headless(
    group: *mut StrataGroupHandle,
    options_json: *const c_char,
    callbacks: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    let Some(raw) = cstr_to_str(options_json) else {
        return std::ptr::null_mut();
    };
    let Ok(mut opts) = serde_json::from_str::<ConnectOptions>(raw) else {
        return std::ptr::null_mut();
    };
    opts.stream_mode = "headless".into();
    spawn_session_with_options(group, opts, callbacks, ctx)
}

#[no_mangle]
pub extern "C" fn strata_rtc_disconnect(handle: *mut StrataRtcHandle) {
    if handle.is_null() {
        return;
    }
    let rtc = unsafe { &*handle };
    let _ = rtc.cmd_tx.try_send(SessionCommand::Disconnect);
}

#[no_mangle]
pub extern "C" fn strata_rtc_network_changed(handle: *mut StrataRtcHandle) {
    if handle.is_null() {
        return;
    }
    let rtc = unsafe { &*handle };
    let _ = rtc.cmd_tx.try_send(SessionCommand::NetworkChanged);
}

#[no_mangle]
pub extern "C" fn strata_rtc_send_input(
    handle: *mut StrataRtcHandle,
    json_ptr: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let Some(raw) = cstr_to_str(json_ptr) else {
        return false;
    };
    let Ok(events) = parse_input_json(raw.as_bytes()) else {
        return false;
    };
    let rtc = unsafe { &*handle };
    rtc.cmd_tx
        .try_send(SessionCommand::InputEvents(events))
        .is_ok()
}

#[no_mangle]
pub extern "C" fn strata_rtc_send_input_bin(
    handle: *mut StrataRtcHandle,
    data: *const u8,
    len: usize,
) -> bool {
    if handle.is_null() || data.is_null() || len == 0 {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let Ok(events) = decode_input_batch(slice) else {
        return false;
    };
    let rtc = unsafe { &*handle };
    rtc.cmd_tx
        .try_send(SessionCommand::InputEvents(events))
        .is_ok()
}

#[no_mangle]
pub extern "C" fn strata_rtc_send_mic_opus(
    handle: *mut StrataRtcHandle,
    data: *const u8,
    len: usize,
) -> bool {
    if handle.is_null() || data.is_null() || len == 0 || len > 1024 {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let rtc = unsafe { &*handle };
    rtc.cmd_tx
        .try_send(SessionCommand::MicOpus(slice.to_vec()))
        .is_ok()
}

#[no_mangle]
pub extern "C" fn strata_rtc_request_keyframe(
    handle: *mut StrataRtcHandle,
    last_good_frame_id: u32,
    force_idr: bool,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let rtc = unsafe { &*handle };
    let last_good = if force_idr || last_good_frame_id == u32::MAX {
        None
    } else {
        Some(last_good_frame_id)
    };
    rtc.cmd_tx
        .try_send(SessionCommand::RequestKeyframe { last_good })
        .is_ok()
}

#[no_mangle]
pub extern "C" fn strata_rtc_send_control(
    handle: *mut StrataRtcHandle,
    json_ptr: *const c_char,
) -> bool {
    strata_rtc_send_control_stream(handle, 0, json_ptr)
}

#[no_mangle]
pub extern "C" fn strata_rtc_send_control_stream(
    handle: *mut StrataRtcHandle,
    stream_id: u8,
    json_ptr: *const c_char,
) -> bool {
    if handle.is_null() {
        return false;
    }
    let Some(raw) = cstr_to_str(json_ptr) else {
        return false;
    };
    let bytes = raw.as_bytes().to_vec();
    let stream = match stream_id {
        1 => ReliableStream::Control,
        2 => ReliableStream::Bulk,
        _ => select_reliable_stream(&bytes),
    };
    let rtc = unsafe { &*handle };
    rtc.cmd_tx
        .try_send(SessionCommand::ControlJson { stream, bytes })
        .is_ok()
}

#[no_mangle]
pub extern "C" fn strata_rtc_destroy(handle: *mut StrataRtcHandle) {
    if !handle.is_null() {
        unsafe {
            drop(Box::from_raw(handle));
        }
    }
}
