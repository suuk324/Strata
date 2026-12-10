mod assist;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JShortArray, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jshort, jsize, jstring, JNI_VERSION_1_6};
use jni::{AttachGuard, JNIEnv, JavaVM};
use opus_pure::{Application, OpusDecoder, OpusEncoder, MAX_PACKET_BYTES};
use strata_core_ffi::{
    spawn_network_diagnostics, strata_free_string, strata_group_destroy, strata_group_diagnose_network,
    strata_group_generate_code, strata_group_inject_lan_peer, strata_group_remove_card,
    strata_group_remove_lan_peer, strata_group_start, strata_group_validate_code,
    strata_rtc_connect_assist, strata_rtc_connect_headless, strata_rtc_connect_manual,
    strata_rtc_connect_v5, strata_rtc_destroy, strata_rtc_disconnect, strata_rtc_network_changed,
    strata_rtc_request_keyframe, strata_rtc_send_control, strata_rtc_send_control_stream,
    strata_rtc_send_input, strata_rtc_send_input_bin, strata_rtc_send_mic_opus,
    strata_test_worker, Callbacks, StrataGroupHandle, StrataRtcHandle,
};

const AUDIO_SAMPLE_RATE: i32 = 48_000;
const AUDIO_CHANNELS: usize = 2;
const AUDIO_FRAME_10MS_SAMPLES: usize = 480;
const OPUS_MAX_FRAME_SAMPLES: usize = 5760;
const MIC_BITRATE_BPS: i32 = 64_000;
const MIC_FRAME_SAMPLES: usize = 960;

static JVM: OnceLock<JavaVM> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ATTACH_GUARD: RefCell<Option<AttachGuard<'static>>> = const { RefCell::new(None) };
}

struct BridgeCtx {
    id: u64,
    callback: GlobalRef,
    active: AtomicBool,
    one_shot_kind: Option<u32>,
    opus_dec: Mutex<Option<(OpusDecoder, Vec<i16>)>>,
}

struct GroupEntry {
    ptr: Mutex<*mut StrataGroupHandle>,
    ctx_id: u64,
}
// Safety: pointer access is serialized through ptr Mutex and cleared on destroy.
unsafe impl Send for GroupEntry {}
unsafe impl Sync for GroupEntry {}

struct RtcEntry {
    ptr: Mutex<*mut StrataRtcHandle>,
    ctx_id: u64,
    mic_encoder: Mutex<Option<(OpusEncoder, Vec<u8>, Vec<i16>)>>,
}
unsafe impl Send for RtcEntry {}
unsafe impl Sync for RtcEntry {}

fn contexts() -> &'static Mutex<HashMap<u64, Arc<BridgeCtx>>> {
    static CTX: OnceLock<Mutex<HashMap<u64, Arc<BridgeCtx>>>> = OnceLock::new();
    CTX.get_or_init(|| Mutex::new(HashMap::new()))
}

fn groups() -> &'static Mutex<HashMap<u64, Arc<GroupEntry>>> {
    static MAP: OnceLock<Mutex<HashMap<u64, Arc<GroupEntry>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rtcs() -> &'static Mutex<HashMap<u64, Arc<RtcEntry>>> {
    static MAP: OnceLock<Mutex<HashMap<u64, Arc<RtcEntry>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_group(handle: jlong) -> Option<Arc<GroupEntry>> {
    groups().lock().ok()?.get(&(handle as u64)).cloned()
}

fn lookup_rtc(handle: jlong) -> Option<Arc<RtcEntry>> {
    rtcs().lock().ok()?.get(&(handle as u64)).cloned()
}

#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut c_void) -> jint {
    let _ = JVM.set(vm);
    JNI_VERSION_1_6
}

fn ensure_jvm(env: &JNIEnv) {
    if JVM.get().is_none() {
        if let Ok(vm) = env.get_java_vm() {
            let _ = JVM.set(vm);
        }
    }
}

fn with_callback_env<F>(f: F)
where
    F: FnOnce(&mut JNIEnv<'_>),
{
    let Some(vm) = JVM.get() else {
        return;
    };
    if let Ok(mut env) = vm.get_env() {
        let _ = env.with_local_frame(16, |env| {
            f(env);
            clear_pending_exception(env);
            Ok::<(), jni::errors::Error>(())
        });
        clear_pending_exception(&mut env);
        return;
    }
    ATTACH_GUARD.with(|cell| {
        if cell.borrow().is_none() {
            if let Ok(guard) = vm.attach_current_thread() {
                *cell.borrow_mut() = Some(guard);
            }
        }
        if let Ok(mut env) = vm.get_env() {
            let _ = env.with_local_frame(16, |env| {
                f(env);
                clear_pending_exception(env);
                Ok::<(), jni::errors::Error>(())
            });
            clear_pending_exception(&mut env);
        }
    });
}

fn clear_pending_exception(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

fn register_ctx(env: &JNIEnv, callback: &JObject, one_shot_kind: Option<u32>) -> Option<(u64, Arc<BridgeCtx>)> {
    if callback.is_null() {
        return None;
    }
    let global = env.new_global_ref(callback).ok()?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let ctx = Arc::new(BridgeCtx {
        id,
        callback: global,
        active: AtomicBool::new(true),
        one_shot_kind,
        opus_dec: Mutex::new(None),
    });
    if let Ok(mut map) = contexts().lock() {
        map.insert(id, ctx.clone());
    }
    Some((id, ctx))
}

fn unregister_ctx(id: u64) {
    if let Ok(mut map) = contexts().lock() {
        if let Some(ctx) = map.remove(&id) {
            ctx.active.store(false, Ordering::Release);
        }
    }
}

fn lookup_ctx(ctx_ptr: *mut c_void) -> Option<Arc<BridgeCtx>> {
    let id = ctx_ptr as usize as u64;
    if id == 0 {
        return None;
    }
    let guard = contexts().lock().ok()?;
    let ctx = guard.get(&id)?.clone();
    if ctx.active.load(Ordering::Acquire) {
        Some(ctx)
    } else {
        None
    }
}

fn should_reset_audio_decoder_for_state(state_json: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(state_json) else {
        return false;
    };
    matches!(
        val.get("state").and_then(|v| v.as_str()),
        Some(
            "reconnecting"
                | "connected"
                | "connected_lan"
                | "connected_p2p"
                | "connected_relay"
                | "disconnected"
        )
    )
}

extern "C" fn c_event_cb(ctx_ptr: *mut c_void, kind: u32, data: *const u8, len: usize) {
    let _ = std::panic::catch_unwind(|| {
        let Some(ctx) = lookup_ctx(ctx_ptr) else {
            return;
        };
        let slice = if data.is_null() || len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        if kind == 2 && should_reset_audio_decoder_for_state(slice) {
            if let Ok(mut dec_guard) = ctx.opus_dec.lock() {
                *dec_guard = None;
            }
        }
        let one_shot_done = ctx.one_shot_kind == Some(kind);
        with_callback_env(|env| {
            let Ok(arr) = env.byte_array_from_slice(slice) else {
                return;
            };
            let arr_obj: JObject<'_> = arr.into();
            let _ = env.call_method(
                &ctx.callback,
                "onEvent",
                "(I[B)V",
                &[JValue::Int(kind as jint), JValue::Object(&arr_obj)],
            );
        });
        if one_shot_done {
            unregister_ctx(ctx.id);
        }
    });
}

extern "C" fn c_video_cb(
    ctx_ptr: *mut c_void,
    data: *const u8,
    len: usize,
    flags: u32,
    codec: u8,
    pts_us: u64,
    width: u32,
    height: u32,
) {
    let _ = std::panic::catch_unwind(|| {
        let Some(ctx) = lookup_ctx(ctx_ptr) else {
            return;
        };
        if data.is_null() || len == 0 {
            return;
        }
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        with_callback_env(|env| {
            let Ok(arr) = env.byte_array_from_slice(slice) else {
                return;
            };
            let arr_obj: JObject<'_> = arr.into();
            let _ = env.call_method(
                &ctx.callback,
                "onVideoFrame",
                "([BIIJII)V",
                &[
                    JValue::Object(&arr_obj),
                    JValue::Int(flags as jint),
                    JValue::Int(codec as jint),
                    JValue::Long(pts_us as jlong),
                    JValue::Int(width as jint),
                    JValue::Int(height as jint),
                ],
            );
        });
    });
}

extern "C" fn c_audio_cb(ctx_ptr: *mut c_void, data: *const u8, len: usize) {
    let _ = std::panic::catch_unwind(|| {
        let Some(ctx) = lookup_ctx(ctx_ptr) else {
            return;
        };
        if len > 0 && data.is_null() {
            return;
        }
        let opus_packet: &[u8] = if len == 0 || data.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        let Ok(mut dec_guard) = ctx.opus_dec.lock() else {
            return;
        };
        if dec_guard.is_none() {
            let Ok(dec) = OpusDecoder::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS) else {
                return;
            };
            *dec_guard = Some((dec, vec![0i16; OPUS_MAX_FRAME_SAMPLES * AUDIO_CHANNELS]));
        }
        let Some((dec, pcm)) = dec_guard.as_mut() else {
            return;
        };
        let decoded = if opus_packet.is_empty() {
            // Real 10ms (480 samples/ch) Opus PLC for confirmed lost audio packets.
            dec.decode_s16(&[], AUDIO_FRAME_10MS_SAMPLES, pcm)
        } else {
            dec.decode_s16(opus_packet, OPUS_MAX_FRAME_SAMPLES, pcm)
                .or_else(|_| dec.decode_s16(&[], AUDIO_FRAME_10MS_SAMPLES, pcm))
        };
        let Ok(samples_per_ch) = decoded else {
            return;
        };
        let total_samples = samples_per_ch * AUDIO_CHANNELS;
        if total_samples == 0 || total_samples > pcm.len() {
            return;
        }
        with_callback_env(|env| {
            let Ok(arr) = env.new_short_array(total_samples as jsize) else {
                return;
            };
            if env
                .set_short_array_region(&arr, 0, &pcm[..total_samples])
                .is_err()
            {
                return;
            }
            let arr_obj: JObject<'_> = arr.into();
            let _ = env.call_method(
                &ctx.callback,
                "onAudioPcm",
                "([S)V",
                &[JValue::Object(&arr_obj)],
            );
        });
    });
}

fn cstr_from_jstring(env: &mut JNIEnv, s: &JString) -> Option<CString> {
    if s.is_null() {
        return None;
    }
    let text: String = env.get_string(s).ok()?.into();
    CString::new(text).ok()
}

fn full_callbacks() -> Callbacks {
    Callbacks {
        event: Some(c_event_cb),
        video: Some(c_video_cb),
        audio: Some(c_audio_cb),
    }
}

fn event_only_callbacks() -> Callbacks {
    Callbacks {
        event: Some(c_event_cb),
        video: None,
        audio: None,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGenerateCode(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    ensure_jvm(&env);
    let ptr = strata_group_generate_code();
    if ptr.is_null() {
        return env.new_string("").map(JString::into_raw).unwrap_or(std::ptr::null_mut());
    }
    let code = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    strata_free_string(ptr);
    env.new_string(code)
        .map(JString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeValidateCode(
    mut env: JNIEnv,
    _class: JClass,
    code: JString,
) -> jboolean {
    ensure_jvm(&env);
    let Some(c_code) = cstr_from_jstring(&mut env, &code) else {
        return 0;
    };
    u8::from(strata_group_validate_code(c_code.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupStart(
    mut env: JNIEnv,
    _class: JClass,
    config_json: JString,
    callback: JObject,
) -> jlong {
    ensure_jvm(&env);
    let Some(c_cfg) = cstr_from_jstring(&mut env, &config_json) else {
        return 0;
    };
    let Some((ctx_id, _ctx)) = register_ctx(&env, &callback, None) else {
        return 0;
    };
    let handle = strata_group_start(
        c_cfg.as_ptr(),
        event_only_callbacks(),
        ctx_id as usize as *mut c_void,
    );
    if handle.is_null() {
        unregister_ctx(ctx_id);
        return 0;
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = groups().lock() {
        map.insert(
            id,
            Arc::new(GroupEntry {
                ptr: Mutex::new(handle),
                ctx_id,
            }),
        );
        id as jlong
    } else {
        unregister_ctx(ctx_id);
        strata_group_destroy(handle);
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupRemoveCard(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    target_device_id: JString,
) -> jboolean {
    let Some(c_id) = cstr_from_jstring(&mut env, &target_device_id) else {
        return 0;
    };
    let Some(entry) = lookup_group(group_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_group_remove_card(*ptr, c_id.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupInjectLanPeer(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    peer_json: JString,
) -> jboolean {
    let Some(c_peer) = cstr_from_jstring(&mut env, &peer_json) else {
        return 0;
    };
    let Some(entry) = lookup_group(group_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_group_inject_lan_peer(*ptr, c_peer.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupRemoveLanPeer(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    device_id: JString,
) -> jboolean {
    let Some(c_id) = cstr_from_jstring(&mut env, &device_id) else {
        return 0;
    };
    let Some(entry) = lookup_group(group_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_group_remove_lan_peer(*ptr, c_id.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupDiagnoseNetwork(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    turn_json: JString,
) -> jboolean {
    let c_turn = cstr_from_jstring(&mut env, &turn_json);
    let Some(entry) = lookup_group(group_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    let turn_ptr: *const c_char = c_turn.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    u8::from(strata_group_diagnose_network(*ptr, turn_ptr))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeGroupDestroy(
    _env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
) {
    let entry = groups()
        .lock()
        .ok()
        .and_then(|mut g| g.remove(&(group_handle as u64)));
    if let Some(entry) = entry {
        unregister_ctx(entry.ctx_id);
        let raw = entry.ptr.lock().map(|mut p| {
            let cur = *p;
            *p = std::ptr::null_mut();
            cur
        });
        if let Ok(ptr) = raw {
            strata_group_destroy(ptr);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeDiagRun(
    mut env: JNIEnv,
    _class: JClass,
    turn_json: JString,
    callback: JObject,
) -> jboolean {
    ensure_jvm(&env);
    let c_turn = cstr_from_jstring(&mut env, &turn_json);
    let Some((ctx_id, _)) = register_ctx(&env, &callback, Some(6)) else {
        return 0;
    };
    struct DiagnosticContext(u64);
    impl Drop for DiagnosticContext {
        fn drop(&mut self) {
            unregister_ctx(self.0);
        }
    }
    spawn_network_diagnostics(
        c_turn.map(|turn| turn.to_string_lossy().into_owned()),
        event_only_callbacks(),
        ctx_id as usize,
        DiagnosticContext(ctx_id),
    );
    1
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeTestWorker(
    mut env: JNIEnv,
    _class: JClass,
    worker_url: JString,
    callback: JObject,
) -> jboolean {
    ensure_jvm(&env);
    let c_url = cstr_from_jstring(&mut env, &worker_url);
    let Some((ctx_id, _)) = register_ctx(&env, &callback, Some(8)) else {
        return 0;
    };
    let url_ptr: *const c_char = c_url.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    let started = strata_test_worker(
        url_ptr,
        event_only_callbacks(),
        ctx_id as usize as *mut c_void,
    );
    if !started {
        unregister_ctx(ctx_id);
        return 0;
    }
    1
}

fn spawn_rtc_session(
    env: &mut JNIEnv,
    group_handle: jlong,
    options_json: &JString,
    callback: &JObject,
    connector: unsafe extern "C" fn(
        *mut StrataGroupHandle,
        *const c_char,
        Callbacks,
        *mut c_void,
    ) -> *mut StrataRtcHandle,
) -> jlong {
    ensure_jvm(env);
    let Some(c_opts) = cstr_from_jstring(env, options_json) else {
        return 0;
    };
    let group_entry = if group_handle == 0 {
        None
    } else {
        lookup_group(group_handle)
    };
    let group_guard = group_entry.as_ref().and_then(|e| e.ptr.lock().ok());
    let group_ptr = group_guard
        .as_deref()
        .copied()
        .unwrap_or(std::ptr::null_mut());
    let Some((ctx_id, _)) = register_ctx(env, callback, None) else {
        return 0;
    };
    let rtc_ptr = unsafe {
        connector(
            group_ptr,
            c_opts.as_ptr(),
            full_callbacks(),
            ctx_id as usize as *mut c_void,
        )
    };
    drop(group_guard);
    if rtc_ptr.is_null() {
        unregister_ctx(ctx_id);
        return 0;
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = rtcs().lock() {
        map.insert(
            id,
            Arc::new(RtcEntry {
                ptr: Mutex::new(rtc_ptr),
                ctx_id,
                mic_encoder: Mutex::new(None),
            }),
        );
        id as jlong
    } else {
        unregister_ctx(ctx_id);
        strata_rtc_destroy(rtc_ptr);
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcConnectV5(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    options_json: JString,
    callback: JObject,
) -> jlong {
    spawn_rtc_session(
        &mut env,
        group_handle,
        &options_json,
        &callback,
        strata_rtc_connect_v5,
    )
}

extern "C" fn connect_assist_adapter(
    _group: *mut StrataGroupHandle,
    opts: *const c_char,
    cb: Callbacks,
    ctx: *mut c_void,
) -> *mut StrataRtcHandle {
    strata_rtc_connect_assist(opts, cb, ctx)
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcConnectAssist(
    mut env: JNIEnv,
    _class: JClass,
    options_json: JString,
    callback: JObject,
) -> jlong {
    spawn_rtc_session(
        &mut env,
        0,
        &options_json,
        &callback,
        connect_assist_adapter,
    )
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcConnectManual(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    options_json: JString,
    callback: JObject,
) -> jlong {
    spawn_rtc_session(
        &mut env,
        group_handle,
        &options_json,
        &callback,
        strata_rtc_connect_manual,
    )
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcConnectHeadless(
    mut env: JNIEnv,
    _class: JClass,
    group_handle: jlong,
    options_json: JString,
    callback: JObject,
) -> jlong {
    spawn_rtc_session(
        &mut env,
        group_handle,
        &options_json,
        &callback,
        strata_rtc_connect_headless,
    )
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcDisconnect(
    _env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
) {
    if let Some(entry) = lookup_rtc(rtc_handle) {
        if let Ok(ptr) = entry.ptr.lock() {
            if !ptr.is_null() {
                strata_rtc_disconnect(*ptr);
            }
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcNetworkChanged(
    _env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
) {
    if let Some(entry) = lookup_rtc(rtc_handle) {
        if let Ok(ptr) = entry.ptr.lock() {
            if !ptr.is_null() {
                strata_rtc_network_changed(*ptr);
            }
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcSendInput(
    mut env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    json: JString,
) -> jboolean {
    let Some(c_json) = cstr_from_jstring(&mut env, &json) else {
        return 0;
    };
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_rtc_send_input(*ptr, c_json.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcSendInputBin(
    env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    data: JByteArray,
) -> jboolean {
    let Ok(bytes) = env.convert_byte_array(data) else {
        return 0;
    };
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_rtc_send_input_bin(*ptr, bytes.as_ptr(), bytes.len()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcSendMicPcm(
    env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    pcm: JShortArray,
    samples_per_channel: jint,
) -> jboolean {
    if samples_per_channel <= 0 {
        return 0;
    }
    let frame_samples = samples_per_channel as usize;
    let needed = frame_samples.saturating_mul(AUDIO_CHANNELS);
    let Ok(len) = env.get_array_length(&pcm) else {
        return 0;
    };
    if (len as usize) < needed {
        return 0;
    }
    let mut buf = vec![0 as jshort; needed];
    if env.get_short_array_region(&pcm, 0, &mut buf).is_err() {
        return 0;
    }
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(mut enc_guard) = entry.mic_encoder.lock() else {
        return 0;
    };
    if enc_guard.is_none() {
        let Ok(mut enc) = OpusEncoder::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, Application::Voip) else {
            return 0;
        };
        enc.bitrate_bps = MIC_BITRATE_BPS;
        *enc_guard = Some((enc, vec![0u8; MAX_PACKET_BYTES], Vec::new()));
    }
    let Some((enc, packet, pending)) = enc_guard.as_mut() else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    pending.extend_from_slice(&buf);
    let mut frames = pending.chunks_exact(MIC_FRAME_SAMPLES * AUDIO_CHANNELS);
    let mut sent = true;
    for samples in &mut frames {
        match enc.encode_s16(samples, MIC_FRAME_SAMPLES, packet) {
            Ok(n) => sent &= strata_rtc_send_mic_opus(*ptr, packet.as_ptr(), n),
            Err(_) => sent = false,
        }
    }
    let consumed = pending.len() - frames.remainder().len();
    pending.drain(..consumed);
    u8::from(sent)
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcRequestKeyframe(
    _env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    last_good_frame_id: jlong,
    force_idr: jboolean,
) -> jboolean {
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_rtc_request_keyframe(
        *ptr,
        last_good_frame_id.clamp(0, u32::MAX as jlong) as u32,
        force_idr != 0,
    ))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcSendControl(
    mut env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    json: JString,
) -> jboolean {
    let Some(c_json) = cstr_from_jstring(&mut env, &json) else {
        return 0;
    };
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_rtc_send_control(*ptr, c_json.as_ptr()))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcSendControlStream(
    mut env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
    stream_id: jint,
    json: JString,
) -> jboolean {
    let Some(c_json) = cstr_from_jstring(&mut env, &json) else {
        return 0;
    };
    let Some(entry) = lookup_rtc(rtc_handle) else {
        return 0;
    };
    let Ok(ptr) = entry.ptr.lock() else {
        return 0;
    };
    if ptr.is_null() {
        return 0;
    }
    u8::from(strata_rtc_send_control_stream(
        *ptr,
        stream_id.clamp(0, 255) as u8,
        c_json.as_ptr(),
    ))
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcResetAudioDecoder(
    _env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
) {
    if let Some(entry) = lookup_rtc(rtc_handle) {
        if let Some(ctx) = contexts()
            .lock()
            .ok()
            .and_then(|map| map.get(&entry.ctx_id).cloned())
        {
            if let Ok(mut dec_guard) = ctx.opus_dec.lock() {
                *dec_guard = None;
            }
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_StrataNative_nativeRtcDestroy(
    _env: JNIEnv,
    _class: JClass,
    rtc_handle: jlong,
) {
    let entry = rtcs()
        .lock()
        .ok()
        .and_then(|mut r| r.remove(&(rtc_handle as u64)));
    if let Some(entry) = entry {
        unregister_ctx(entry.ctx_id);
        let raw = entry.ptr.lock().map(|mut p| {
            let cur = *p;
            *p = std::ptr::null_mut();
            cur
        });
        if let Ok(ptr) = raw {
            strata_rtc_destroy(ptr);
        }
    }
}
