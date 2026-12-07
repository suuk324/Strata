use std::ffi::{c_char, CStr, CString};
use std::net::SocketAddr;
use std::ptr;

use lumadesk_proto::assist::{udp::AssistSocket, AssistEvent};
use serde_json::{json, Value};

/// Apple mobile assistance is always screen sharing. The handle must be used
/// on a single serial queue until its one owning caller closes it.
#[no_mangle]
pub unsafe extern "C" fn strata_share_open(bind: *const c_char) -> *mut AssistSocket {
    if bind.is_null() {
        return ptr::null_mut();
    }
    let address = unsafe { CStr::from_ptr(bind) }
        .to_str()
        .ok()
        .and_then(|value| value.parse::<SocketAddr>().ok());
    address
        .and_then(|address| AssistSocket::bind(address, "Strata iPhone / iPad".into(), false).ok())
        .map_or(ptr::null_mut(), |socket| Box::into_raw(Box::new(socket)))
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_info(socket: *const AssistSocket) -> *mut c_char {
    let Some(socket) = (unsafe { socket.as_ref() }) else {
        return ptr::null_mut();
    };
    let Ok(address) = socket.address() else {
        return ptr::null_mut();
    };
    serial_json(
        json!({"address":address.to_string(),"pin":socket.pin(),"fingerprint":socket.fingerprint()}),
    )
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_poll(socket: *mut AssistSocket) -> *mut c_char {
    let Some(socket) = (unsafe { socket.as_mut() }) else {
        return ptr::null_mut();
    };
    let Ok(events) = socket.poll() else {
        return ptr::null_mut();
    };
    serial_json(json!(events
        .into_iter()
        .filter_map(|event| match event {
            AssistEvent::Request { name, session_id } =>
                Some(json!({"type":"request","helper":name,"id":session_id})),
            AssistEvent::RequestEnded { session_id } =>
                Some(json!({"type":"request_ended","id":session_id})),
            AssistEvent::Started => Some(json!({"type":"started"})),
            AssistEvent::Keyframe => Some(json!({"type":"keyframe"})),
            AssistEvent::Ended => Some(json!({"type":"ended"})),
            AssistEvent::Input(_) => None,
        })
        .collect::<Vec<_>>()))
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_answer(
    socket: *mut AssistSocket,
    session_id: u32,
    allow: bool,
) -> bool {
    let Some(socket) = (unsafe { socket.as_mut() }) else {
        return false;
    };
    if allow {
        socket.approve(session_id, false).unwrap_or(false)
    } else {
        socket.deny(session_id).unwrap_or(false)
    }
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_format(
    socket: *mut AssistSocket,
    width: u32,
    height: u32,
) -> bool {
    unsafe { socket.as_mut() }.is_some_and(|socket| socket.video_size(width, height).is_ok())
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_video(
    socket: *mut AssistSocket,
    id: u32,
    time_us: u64,
    key: bool,
    data: *const u8,
    len: usize,
) -> bool {
    let Some(socket) = (unsafe { socket.as_mut() }) else {
        return false;
    };
    if data.is_null() || len == 0 || len > 3 * 1024 * 1024 {
        return false;
    }
    socket
        .video(id, time_us, key, unsafe {
            std::slice::from_raw_parts(data, len)
        })
        .is_ok()
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_close(socket: *mut AssistSocket) {
    if socket.is_null() {
        return;
    }
    let mut socket = unsafe { Box::from_raw(socket) };
    let _ = socket.stop();
}

#[no_mangle]
pub unsafe extern "C" fn strata_share_free_string(value: *mut c_char) {
    if !value.is_null() {
        drop(unsafe { CString::from_raw(value) });
    }
}

fn serial_json(value: Value) -> *mut c_char {
    CString::new(value.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use lumadesk_proto::client::session::{
        ConnectionIdentity, Credential, StreamClient, StreamEvent,
    };

    fn take_json(value: *mut c_char) -> Value {
        assert!(!value.is_null());
        unsafe {
            let json = CStr::from_ptr(value).to_bytes();
            let result = serde_json::from_slice(json);
            strata_share_free_string(value);
            result.unwrap()
        }
    }

    #[test]
    fn returns_local_invitation_and_closes_its_own_socket() {
        let bind = CString::new("127.0.0.1:0").unwrap();
        unsafe {
            let socket = strata_share_open(bind.as_ptr());
            assert!(!socket.is_null());
            let value = take_json(strata_share_info(socket));
            assert_eq!(value["pin"].as_str().unwrap().len(), 6);
            assert!(value["address"].as_str().unwrap().starts_with("127.0.0.1:"));
            assert!(strata_share_format(socket, 720, 1280));
            assert_eq!(take_json(strata_share_poll(socket)), json!([]));
            strata_share_close(socket);
        }
    }

    #[test]
    fn owner_denies_then_allows_read_only_and_stops_sharing() {
        const FRAME: &[u8] = &[0, 0, 0, 1, 0x65, 0x21, 0x42];
        let bind = CString::new("127.0.0.1:0").unwrap();
        let socket = unsafe { strata_share_open(bind.as_ptr()) };
        assert!(!socket.is_null());
        let invite = take_json(unsafe { strata_share_info(socket) });
        let address = invite["address"].as_str().unwrap().parse().unwrap();
        let pin = invite["pin"].as_str().unwrap();
        let fingerprint = invite["fingerprint"].as_str().unwrap();
        assert!(unsafe { strata_share_format(socket, 640, 360) });

        thread::scope(|scope| {
            let (frame_received, wait_for_frame) = mpsc::channel();
            let viewer = scope.spawn(move || {
                let connect = |id| {
                    StreamClient::connect_reporting(
                        address,
                        ConnectionIdentity {
                            client_id: id,
                            client_name: "Isolated viewer",
                            platform: "windows",
                            host_fingerprint: fingerprint,
                            pinned_host_identity: None,
                        },
                        Credential::Pin(pin),
                        || false,
                        |_| {},
                    )
                };
                let denied = connect("denied-viewer")
                    .err()
                    .expect("owner must deny the first viewer");
                assert_eq!(denied.to_string(), "协助请求未获得授权");
                let mut session = connect("approved-viewer").unwrap();
                assert!(!session.allow_input());
                session.start(640, 360, 30).unwrap();
                let deadline = Instant::now() + Duration::from_secs(4);
                let mut received = false;
                while Instant::now() < deadline {
                    for event in session.poll().unwrap() {
                        match event {
                            StreamEvent::Frame(frame) => {
                                assert_eq!(frame.data, FRAME);
                                assert!(!session.allow_input());
                                frame_received.send(()).unwrap();
                                received = true;
                            }
                            StreamEvent::SharingStopped => {
                                assert!(received);
                                assert!(session.poll().unwrap().is_empty());
                                return;
                            }
                            StreamEvent::InputPermission(true) => {
                                panic!("Apple sharing enabled input")
                            }
                            _ => {}
                        }
                    }
                }
                panic!("viewer did not receive the frame and owner close");
            });

            let deadline = Instant::now() + Duration::from_secs(8);
            let mut requests = Vec::new();
            let mut started = false;
            let mut received = false;
            while Instant::now() < deadline && !viewer.is_finished() {
                let updates = take_json(unsafe { strata_share_poll(socket) });
                for event in updates.as_array().unwrap() {
                    match event["type"].as_str().unwrap() {
                        "request" => {
                            assert_eq!(event["helper"], "Isolated viewer");
                            let id = event["id"].as_u64().unwrap() as u32;
                            if let Some(&denied) = requests.first() {
                                assert_ne!(id, denied);
                                assert!(!unsafe { strata_share_answer(socket, denied, true) });
                            }
                            assert!(unsafe {
                                strata_share_answer(socket, id, !requests.is_empty())
                            });
                            requests.push(id);
                        }
                        "started" => started = true,
                        "keyframe" if started => {
                            assert!(unsafe {
                                strata_share_video(socket, 1, 1, true, FRAME.as_ptr(), FRAME.len())
                            });
                        }
                        kind => panic!("unexpected sharing event: {kind}"),
                    }
                }
                if wait_for_frame.try_recv().is_ok() {
                    received = true;
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            unsafe { strata_share_close(socket) };
            viewer.join().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(received);
        });
    }
}
