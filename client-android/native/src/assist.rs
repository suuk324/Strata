use std::cell::RefCell;
use std::ptr;

use anyhow::{anyhow, ensure, Result};
use jni::objects::{JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use jni::JNIEnv;
use lumadesk_proto::assist::{udp::AssistSocket, AssistEvent};
use lumadesk_proto::client::recovery::RecoverableStream;
use lumadesk_proto::client::session::{
    CloseOutcome, ConnectionIdentity, Credential, StreamEvent,
};
use lumadesk_proto::client::wan::{connect_with_fallback, resolve_address};
use lumadesk_proto::media::InputEvent;
use serde::Deserialize;
use serde_json::{json, Value};

static SESSION: std::sync::Mutex<Option<RecoverableStream>> = std::sync::Mutex::new(None);
static ASSISTANCE: std::sync::Mutex<Option<AssistSocket>> = std::sync::Mutex::new(None);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum AssistCommand {
    Open { name: String, bind: String },
    Approve { session_id: u32 },
    Deny { session_id: u32 },
    Input { enabled: bool },
    Format { width: u32, height: u32 },
    Poll,
    Stop,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum ViewerCommand {
    Quality { high: bool },
    Privacy { enabled: bool },
    ListWindows,
    SelectWindow { hwnd: Option<u64> },
}

#[derive(Deserialize)]
struct ConnectRequest {
    address: String,
    fingerprint: String,
    identity: Option<[u8; 32]>,
    client_id: String,
    pin: Option<String>,
    token: Option<String>,
    device_code: Option<String>,
    #[serde(default)]
    use_relay: bool,
    high_quality: bool,
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_connect(
    mut env: JNIEnv,
    _class: JClass,
    raw: JString,
    stop: JObject,
    notice: JObject,
) -> jstring {
    let outcome = (|| -> Result<jstring> {
        let raw: String = env.get_string(&raw)?.into();
        let request: ConnectRequest = serde_json::from_str(&raw)?;
        let payload = connection_callbacks(&mut env, &stop, &notice, |stopped, notify| {
            connect(request, stopped, notify)
        })?;
        Ok(env.new_string(payload.to_string())?.into_raw())
    })();
    report(&mut env, outcome, ptr::null_mut())
}

fn connection_callbacks<T>(
    env: &mut JNIEnv,
    stop: &JObject,
    notice: &JObject,
    operation: impl FnOnce(&dyn Fn() -> bool, &mut dyn FnMut(&str)) -> Result<T>,
) -> Result<T> {
    let env = RefCell::new(env);
    operation(
        &|| {
            let mut env = env.borrow_mut();
            let stopped = env.call_method(stop, "getAsBoolean", "()Z", &[])
                .and_then(|result| result.z())
                .unwrap_or(true);
            super::clear_pending_exception(&mut env);
            stopped
        },
        &mut |message| {
            let mut env = env.borrow_mut();
            if let Ok(text) = env.new_string(message) {
                let text = env.auto_local(text);
                let _ = env.call_method(
                    notice,
                    "accept",
                    "(Ljava/lang/Object;)V",
                    &[JValue::Object(text.as_ref())],
                );
            }
            super::clear_pending_exception(&mut env);
        },
    )
}

fn connect(
    request: ConnectRequest,
    stopped: impl Fn() -> bool,
    notice: impl FnMut(&str),
) -> Result<Value> {
    ensure!(SESSION.lock().map_err(|_| anyhow!("远控会话锁不可用"))?.is_none(), "已有一个远控会话");
    let credential = match (&request.pin, &request.token) {
        (Some(pin), _) => Credential::Pin(pin),
        (None, Some(token)) => Credential::Token(token),
        _ => return Err(anyhow!("请先配对设备")),
    };
    let identity = ConnectionIdentity {
        client_id: &request.client_id,
        client_name: "Strata Android",
        platform: "android",
        host_fingerprint: &request.fingerprint,
        pinned_host_identity: request.identity,
    };
    let relay_code = request.device_code.as_deref().filter(|_| request.use_relay);
    let mut client = connect_with_fallback(
        resolve_address(&request.address),
        identity,
        credential,
        relay_code,
        stopped,
        notice,
    )?;
    let payload = json!({
        "name": client.host_name(),
        "token": client.pairing_token().or(request.token.as_deref()),
        "identity": client.host_identity(),
        "device_code": client.host_device_code().or(request.device_code.as_deref()),
        "input": client.allow_input(),
        "window_capture": client.supports_window_capture(),
        "privacy": client.privacy_mode(),
    });
    let (width, height, fps) = if request.high_quality {
        (1920, 1080, 60)
    } else {
        (1280, 720, 30)
    };
    client.start_with_audio(width, height, fps, true)?;
    let mut session = SESSION.lock().map_err(|_| anyhow!("远控会话锁不可用"))?;
    ensure!(session.is_none(), "已有一个远控会话");
    *session = Some(RecoverableStream::new(
        client,
        &request.address,
        identity,
        request.token.as_deref(),
        relay_code,
        (width, height, fps),
    ));
    Ok(payload)
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_recover(
    mut env: JNIEnv,
    _class: JClass,
    stop: JObject,
    notice: JObject,
) -> jboolean {
    let outcome = connection_callbacks(&mut env, &stop, &notice, |stopped, notify| {
        with_client(|client| client.recover(stopped, notify)).map(u8::from)
    });
    report(&mut env, outcome, 0)
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_command(
    mut env: JNIEnv,
    _class: JClass,
    raw: JString,
) {
    let outcome = (|| -> Result<()> {
        let raw: String = env.get_string(&raw)?.into();
        let command: ViewerCommand = serde_json::from_str(&raw)?;
        with_client(|client| match command {
            ViewerCommand::Quality { high: true } => client.change_quality(1920, 1080, 60),
            ViewerCommand::Quality { high: false } => client.change_quality(1280, 720, 30),
            ViewerCommand::Privacy { enabled } => client.change_privacy(enabled),
            ViewerCommand::ListWindows => client.request_capture_windows(),
            ViewerCommand::SelectWindow { hwnd } => client.select_capture_window(hwnd),
        })
    })();
    report(&mut env, outcome, ());
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_poll(
    mut env: JNIEnv,
    _class: JClass,
) -> jbyteArray {
    let outcome = (|| -> Result<jbyteArray> {
        let events = with_client(RecoverableStream::poll)?;
        let encoded = encode_events(events)?;
        Ok(env.byte_array_from_slice(&encoded)?.into_raw())
    })();
    report(&mut env, outcome, ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_sendInput(
    mut env: JNIEnv,
    _class: JClass,
    raw: JByteArray,
) {
    let outcome = (|| -> Result<()> {
        let bytes = env.convert_byte_array(raw)?;
        ensure!(bytes.len() <= 8192, "输入消息过长");
        let events: Vec<InputEvent> = serde_json::from_slice(&bytes)?;
        with_client(|client| client.send_input(&events))
    })();
    report(&mut env, outcome, ());
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_movePointer(
    mut env: JNIEnv,
    _class: JClass,
    x: jint,
    y: jint,
) {
    let outcome = (|| -> Result<()> {
        let (x, y) = (u16::try_from(x)?, u16::try_from(y)?);
        with_client(|client| client.move_pointer(x, y))
    })();
    report(&mut env, outcome, ());
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_resetDecoder(
    mut env: JNIEnv,
    _class: JClass,
) {
    let outcome = with_client(|client| {
        client.request_decoder_reset();
        Ok(())
    });
    report(&mut env, outcome, ());
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeClient_close(
    _env: JNIEnv,
    _class: JClass,
    await_receipt: jboolean,
) -> jint {
    let client = SESSION.lock().ok().and_then(|mut session| session.take());
    if await_receipt == 0 {
        return 0;
    }
    match client.and_then(|client| client.close().ok()) {
        Some(CloseOutcome::Confirmed) => 1,
        Some(CloseOutcome::AudioRestoreFailed) => 2,
        _ => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeAssist_command(
    mut env: JNIEnv,
    _class: JClass,
    raw: JString,
) -> jstring {
    let outcome = (|| -> Result<jstring> {
        let raw: String = env.get_string(&raw)?.into();
        let command = serde_json::from_str(&raw)?;
        let mut state = ASSISTANCE.lock().map_err(|_| anyhow!("协助会话锁不可用"))?;
        let reply = assist_command(&mut state, command)?;
        Ok(env.new_string(reply.to_string())?.into_raw())
    })();
    report(&mut env, outcome, ptr::null_mut())
}

fn assist_command(state: &mut Option<AssistSocket>, command: AssistCommand) -> Result<Value> {
    match command {
        AssistCommand::Open { name, bind } => {
            ensure!(state.is_none(), "已有一个局域网协助会话");
            let socket = AssistSocket::bind(bind.parse()?, name.chars().take(60).collect(), true)?;
            let reply = json!({
                "pin": socket.pin(),
                "fingerprint": socket.fingerprint(),
                "port": socket.address()?.port()
            });
            *state = Some(socket);
            return Ok(reply);
        }
        AssistCommand::Stop => {
            if let Some(mut socket) = state.take() {
                socket.stop()?;
            }
            return Ok(Value::Null);
        }
        _ => {}
    }
    let socket = state.as_mut().ok_or_else(|| anyhow!("当前没有协助会话"))?;
    match command {
        AssistCommand::Approve { session_id } => return Ok(json!(socket.approve(session_id, false)?)),
        AssistCommand::Deny { session_id } => return Ok(json!(socket.deny(session_id)?)),
        AssistCommand::Input { enabled } => socket.input(enabled)?,
        AssistCommand::Format { width, height } => socket.video_size(width, height)?,
        AssistCommand::Poll => {
            let events = socket
                .poll()?
                .into_iter()
                .map(|event| match event {
                    AssistEvent::Request { name, session_id } => {
                        json!({"type":"request", "name":name, "session_id":session_id})
                    }
                    AssistEvent::RequestEnded { session_id } => {
                        json!({"type":"request_ended", "session_id":session_id})
                    }
                    AssistEvent::Started => json!({"type":"started"}),
                    AssistEvent::Keyframe => json!({"type":"keyframe"}),
                    AssistEvent::Input(events) => json!({"type":"input","events":events}),
                    AssistEvent::Ended => json!({"type":"ended"}),
                })
                .collect::<Vec<_>>();
            return Ok(json!(events));
        }
        AssistCommand::Open { .. } | AssistCommand::Stop => unreachable!(),
    }
    Ok(Value::Null)
}

#[no_mangle]
pub extern "system" fn Java_com_strata_remote_NativeAssist_frame(
    mut env: JNIEnv,
    _class: JClass,
    data: JByteArray,
    id: jint,
    timestamp: jlong,
    key: jboolean,
) {
    let outcome = (|| -> Result<()> {
        let frame = env.convert_byte_array(data)?;
        ASSISTANCE.lock().map_err(|_| anyhow!("协助会话锁不可用"))?
            .as_mut()
            .ok_or_else(|| anyhow!("当前没有协助会话"))?
            .video(id as u32, u64::try_from(timestamp)?, key != 0, &frame)
    })();
    report(&mut env, outcome, ());
}

fn with_client<T>(run: impl FnOnce(&mut RecoverableStream) -> Result<T>) -> Result<T> {
    let mut slot = SESSION.lock().map_err(|_| anyhow!("远控会话锁不可用"))?;
    let client = slot.as_mut().ok_or_else(|| anyhow!("当前没有远控会话"))?;
    run(client)
}

fn report<T>(env: &mut JNIEnv, outcome: Result<T>, fallback: T) -> T {
    match outcome {
        Ok(value) => value,
        Err(error) => {
            let _ = env.throw_new("java/lang/IllegalStateException", error.to_string());
            fallback
        }
    }
}

fn encode_events(events: Vec<StreamEvent>) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for event in events {
        let control = match event {
            StreamEvent::Frame(frame) => {
                bytes.push(1);
                bytes.extend_from_slice(&u32::try_from(9 + frame.data.len())?.to_le_bytes());
                bytes.extend_from_slice(&frame.timestamp_us.to_le_bytes());
                bytes.push(u8::from(frame.keyframe));
                bytes.extend(frame.data);
                continue;
            }
            StreamEvent::Clipboard(_) => continue,
            StreamEvent::Audio(packet) => {
                bytes.push(2);
                bytes.extend_from_slice(&u32::try_from(packet.data.len())?.to_le_bytes());
                bytes.extend(packet.data);
                continue;
            }
            StreamEvent::CaptureWindows(response) => json!({"type":"windows", "windows":response.windows}),
            StreamEvent::PrivacyState(mode) => json!({"type":"privacy", "mode":mode}),
            StreamEvent::Started(start) => {
                json!({"type":"started", "width":start.width, "height":start.height, "fps":start.fps,
                    "format_frame":start.first_video_frame_id, "audio":start.audio_codec == "pcm",
                    "capture_hwnd":start.capture_hwnd})
            }
            StreamEvent::InputPermission(allowed) => json!({"type":"input", "enabled":allowed}),
            StreamEvent::Notice(message) => json!({"type":"notice", "message":message}),
            StreamEvent::Rtt(rtt) => json!({"type":"rtt", "milliseconds":rtt.as_millis()}),
            StreamEvent::HostClosed => json!({"type":"closed", "message":"被控端已结束远控"}),
            StreamEvent::SharingStopped => json!({"type":"closed", "message":"机主已停止屏幕共享"}),
            StreamEvent::Recovering(message) => json!({"type":"recovering", "message":message}),
            StreamEvent::LinkLost => json!({"type":"error", "message":"连接已断开，请重试"}),
            StreamEvent::FirstFrameTimeout => json!({"type":"error", "message":"未收到远程画面"}),
        };
        let payload = serde_json::to_vec(&control)?;
        bytes.push(0);
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend(payload);
    }
    Ok(bytes)
}
