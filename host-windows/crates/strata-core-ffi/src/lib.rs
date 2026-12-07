use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::slice;
use std::sync::{LazyLock, Mutex};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};
use strata_core::group::{EnvelopeContext, GroupSecret};
use strata_core::hub::{CardRecord, GroupHubClient, Role};
use tokio::sync::{mpsc, oneshot};

mod rtc;
mod turn;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Callbacks {
    event: Option<extern "C" fn(*mut c_void, u32, *const u8, usize)>,
    video: Option<extern "C" fn(*mut c_void, *const u8, usize, u32, u8, u64, u32, u32)>,
    audio: Option<extern "C" fn(*mut c_void, *const u8, usize)>,
}

#[derive(Clone, Copy)]
struct Sink {
    callbacks: Callbacks,
    context: usize,
}

impl Sink {
    fn event(self, kind: u32, data: &[u8]) {
        if let Some(callback) = self.callbacks.event {
            callback(self.context as *mut c_void, kind, data.as_ptr(), data.len());
        }
    }

    fn state(self, state: &str, error: Option<&str>) {
        self.event(
            2,
            serde_json::json!({"state":state,"error":error})
                .to_string()
                .as_bytes(),
        );
    }
}

#[derive(Deserialize)]
struct Card {
    name: String,
    os: String,
    gpu: String,
    resolution: String,
    fingerprint: String,
    #[serde(default)]
    device_code: Option<String>,
    identity_pub_b64: Option<String>,
    mac: Option<String>,
    allow_direct: bool,
}

#[derive(Serialize)]
struct Device {
    device_id: String,
    device_code: String,
    host_name: String,
    os: String,
    gpu_name: String,
    resolution: String,
    online: bool,
    mac_addr: Option<String>,
    identity_pub_b64: Option<String>,
    updated_at: u64,
    allow_direct: bool,
}

fn insert_card(devices: &mut BTreeMap<String, Device>, secret: &GroupSecret, record: CardRecord) {
    let context = EnvelopeContext::Card {
        device: &record.device_id,
    };
    if let Ok(card) = secret.open::<Card>(&context, &record.ciphertext) {
        devices.insert(
            record.device_id.clone(),
            Device {
                device_id: record.device_id,
                device_code: card.device_code.unwrap_or(card.fingerprint),
                host_name: card.name,
                os: card.os,
                gpu_name: card.gpu,
                resolution: card.resolution,
                online: record.online,
                mac_addr: card.mac,
                identity_pub_b64: card.identity_pub_b64,
                updated_at: record.updated_at,
                allow_direct: card.allow_direct,
            },
        );
    }
}

enum Command {
    Connect { target: String, hevc: bool },
    Disconnect,
    Restart,
    Send { control: bool, bytes: Vec<u8> },
}

struct Worker {
    commands: mpsc::Sender<Command>,
    stop: oneshot::Sender<()>,
    thread: JoinHandle<()>,
}

const MAX_TEXT: usize = 4096;
static WORKERS: LazyLock<Mutex<(u64, HashMap<u64, Worker>)>> =
    LazyLock::new(|| Mutex::new((1, HashMap::new())));

unsafe fn bytes<'a>(ptr: *const u8, len: usize, max: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() || len > max {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(ptr, len) })
}

unsafe fn string<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    std::str::from_utf8(unsafe { bytes(ptr, len, MAX_TEXT) }?).ok()
}

#[no_mangle]
pub unsafe extern "C" fn strata_group_generate_code(out: *mut u8, capacity: usize) -> usize {
    let code = GroupSecret::generate().code();
    if !out.is_null() && capacity >= code.len() {
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), out, code.len()) };
    }
    code.len()
}

#[no_mangle]
pub unsafe extern "C" fn strata_group_validate_code(code: *const u8, len: usize) -> u8 {
    unsafe { string(code, len) }
        .is_some_and(|code| GroupSecret::from_code(code).is_ok())
        .into()
}

#[no_mangle]
pub unsafe extern "C" fn strata_group_start(
    code: *const u8,
    code_len: usize,
    worker: *const u8,
    worker_len: usize,
    device: *const u8,
    device_len: usize,
    callbacks: Callbacks,
    context: *mut c_void,
) -> u64 {
    let Some(secret) =
        unsafe { string(code, code_len) }.and_then(|s| GroupSecret::from_code(s).ok())
    else {
        return 0;
    };
    let (Some(worker), Some(local)) = (unsafe { string(worker, worker_len) }, unsafe {
        string(device, device_len)
    }) else {
        return 0;
    };
    let Ok(hub) = GroupHubClient::new(worker, &secret.room_id(), local, Role::Client) else {
        return 0;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 0;
    };
    let sink = Sink {
        callbacks,
        context: context as usize,
    };
    let local = local.to_owned();
    let (commands, inbox) = mpsc::channel(128);
    let (stop, shutdown) = oneshot::channel();
    let Ok(thread) = std::thread::Builder::new()
        .name("strata-core".into())
        .spawn(move || {
            runtime.block_on(rtc::run(hub, secret, local, sink, inbox, shutdown));
        })
    else {
        return 0;
    };
    let mut registry = WORKERS.lock().unwrap();
    let id = registry.0;
    registry.0 += 1;
    registry.1.insert(
        id,
        Worker {
            commands,
            stop,
            thread,
        },
    );
    id
}

fn submit(handle: u64, command: Command) -> u8 {
    WORKERS
        .lock()
        .unwrap()
        .1
        .get(&handle)
        .is_some_and(|worker| worker.commands.try_send(command).is_ok())
        .into()
}

#[no_mangle]
pub extern "C" fn strata_group_destroy(handle: u64) {
    let worker = {
        let mut registry = WORKERS.lock().unwrap();
        if registry
            .1
            .get(&handle)
            .is_some_and(|w| w.thread.thread().id() == std::thread::current().id())
        {
            return;
        }
        registry.1.remove(&handle)
    };
    if let Some(worker) = worker {
        let _ = worker.stop.send(());
        let _ = worker.thread.join();
    }
}

#[no_mangle]
pub unsafe extern "C" fn strata_rtc_connect(handle: u64, target: *const u8, len: usize) -> u8 {
    unsafe { strata_rtc_connect_with_codec(handle, target, len, 0) }
}

#[no_mangle]
pub unsafe extern "C" fn strata_rtc_connect_with_codec(
    handle: u64,
    target: *const u8,
    len: usize,
    prefer_hevc: u8,
) -> u8 {
    let Some(target) = (unsafe { string(target, len) }).filter(|target| {
        (1..=128).contains(&target.len())
            && target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }) else {
        return 0;
    };
    submit(
        handle,
        Command::Connect {
            target: target.into(),
            hevc: prefer_hevc != 0,
        },
    )
}

#[no_mangle]
pub extern "C" fn strata_rtc_disconnect(handle: u64) -> u8 {
    submit(handle, Command::Disconnect)
}

#[no_mangle]
pub extern "C" fn strata_rtc_network_changed(handle: u64) -> u8 {
    submit(handle, Command::Restart)
}

#[no_mangle]
pub unsafe extern "C" fn strata_rtc_send_input(handle: u64, data: *const u8, len: usize) -> u8 {
    unsafe { send(handle, data, len, false, 4096) }
}

#[no_mangle]
pub unsafe extern "C" fn strata_rtc_send_control(handle: u64, data: *const u8, len: usize) -> u8 {
    unsafe { send(handle, data, len, true, 262_144) }
}

unsafe fn send(handle: u64, data: *const u8, len: usize, control: bool, max: usize) -> u8 {
    let Some(data) = unsafe { bytes(data, len, max) }.filter(|data| !data.is_empty()) else {
        return 0;
    };
    submit(
        handle,
        Command::Send {
            control,
            bytes: data.to_vec(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_code_and_handle_lifecycle() {
        let mut buffer = [0u8; 128];
        let len = unsafe { strata_group_generate_code(buffer.as_mut_ptr(), buffer.len()) };
        assert!(buffer[..len].starts_with(b"STRATA-GRP-"));
        assert_eq!(
            unsafe { strata_group_validate_code(buffer.as_ptr(), len) },
            1
        );
        assert_eq!(
            unsafe { strata_group_validate_code(buffer.as_ptr(), len - 1) },
            0
        );
        assert_eq!(
            unsafe { strata_group_validate_code(std::ptr::null(), len) },
            0
        );
        let callbacks = Callbacks {
            event: None,
            video: None,
            audio: None,
        };
        let worker = b"ws://127.0.0.1:1";
        let launch = || unsafe {
            strata_group_start(
                buffer.as_ptr(),
                len,
                worker.as_ptr(),
                worker.len(),
                b"test-client".as_ptr(),
                b"test-client".len(),
                callbacks,
                std::ptr::null_mut(),
            )
        };
        let handle = launch();
        assert_ne!(handle, 0);
        assert_eq!(strata_rtc_network_changed(handle), 1);
        strata_group_destroy(handle);
        assert_eq!(strata_rtc_network_changed(handle), 0);
        let joined = launch();
        assert_ne!(joined, handle);
        assert_ne!(joined, 0);
        strata_group_destroy(joined);
    }

    #[test]
    fn card_envelope_binds_device_id() {
        let secret = GroupSecret::generate();
        let value = serde_json::json!({"name":"Desktop","os":"Windows","gpu":"GPU",
            "resolution":"1920x1080","fingerprint":"abc","mac":null,"allow_direct":true});
        let ciphertext = secret
            .seal(&EnvelopeContext::Card { device: "host" }, &value)
            .unwrap();
        let mut cards = BTreeMap::new();
        insert_card(
            &mut cards,
            &secret,
            CardRecord {
                device_id: "forged".into(),
                ciphertext: ciphertext.clone(),
                updated_at: 5,
                online: true,
            },
        );
        assert!(cards.is_empty());
        insert_card(
            &mut cards,
            &secret,
            CardRecord {
                device_id: "host".into(),
                ciphertext,
                updated_at: 5,
                online: true,
            },
        );
        assert_eq!(cards["host"].host_name, "Desktop");
        assert!(cards["host"].online && cards["host"].allow_direct);
    }
}
