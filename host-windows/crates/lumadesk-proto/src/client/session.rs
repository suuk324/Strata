//! Blocking client session for a platform-owned network worker.

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};

use super::turn_relay::TurnRelay;
use super::turn_socket::udp_recv;
use super::video::{EncodedFrame, VideoReceiver};
use super::{ClientHandshake, ClientPacket, ClientTransport};
use crate::control::{
    AuthRequest, AuthResponse, ClipboardSync, ControlMsgType, DisplayInfo, HostNoticeMsg, HostStateSync, PingPong,
    StartStreamRequest, StreamStartedResponse, WindowListResp,
};
#[cfg(feature = "controller-wan")]
use crate::control::{PrivacyModeMsg, SelectCaptureWindow, UpdateStreamConfig};
use crate::media::{
    AudioCodecId, AudioPacket, InputEvent, UdpChannel, VideoShard, SESSION_CLOSE_AUDIO_RESTORE_FAILED,
    SESSION_CLOSE_CONFIRMED, SESSION_CLOSE_REQUEST, SESSION_CLOSE_SHARING_STOPPED,
};

const RECEIVE_WAIT: Duration = Duration::from_millis(12);
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(4);
const FIRST_FRAME_LIMIT: Duration = Duration::from_secs(8);
const LINK_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub struct ConnectionIdentity<'a> {
    pub client_id: &'a str,
    pub client_name: &'a str,
    pub platform: &'a str,
    pub host_fingerprint: &'a str,
    pub pinned_host_identity: Option<[u8; 32]>,
}

#[derive(Clone, Copy)]
pub enum Credential<'a> {
    Pin(&'a str),
    Token(&'a str),
}

#[derive(Debug, thiserror::Error)]
#[error("电脑端握手超时或不可达，请核对地址和网络")]
pub struct HostUnreachable;

pub enum StreamEvent {
    Started(StreamStartedResponse),
    Frame(EncodedFrame),
    Audio(AudioPacket),
    Clipboard(String),
    CaptureWindows(WindowListResp),
    PrivacyState(String),
    InputPermission(bool),
    Notice(String),
    Rtt(Duration),
    HostClosed,
    SharingStopped,
    LinkLost,
    FirstFrameTimeout,
    Recovering(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Confirmed,
    AudioRestoreFailed,
    Unconfirmed,
}

pub struct StreamClient {
    path: DatagramPath,
    transport: ClientTransport,
    buffer: [u8; 4096],
    pair: AuthResponse,
    video: VideoReceiver,
    stream_started: bool,
    first_frame: bool,
    ended: bool,
    allow_input: bool,
    privacy_mode: Option<String>,
    pcm_audio_requested: bool,
    last_audio_frame: Option<u32>,
    opened_at: Instant,
    last_received: Instant,
    next_ping: Instant,
    next_keyframe_request: Instant,
}

enum DatagramPath {
    Direct(UdpSocket),
    Relay(Box<TurnRelay>),
}

impl DatagramPath {
    fn send(&mut self, packet: &[u8]) -> Result<()> {
        match self {
            Self::Direct(socket) => {
                socket.send(packet)?;
                Ok(())
            }
            Self::Relay(path) => path.send(packet),
        }
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<usize>> {
        match self {
            Self::Direct(socket) => udp_recv(socket, buffer).context("连接电脑时网络出错"),
            Self::Relay(path) => path.recv(buffer),
        }
    }
}

impl StreamClient {
    pub fn connect(
        addr: SocketAddr,
        identity: ConnectionIdentity<'_>,
        credential: Credential<'_>,
        stopped: impl Fn() -> bool,
    ) -> Result<Self> {
        Self::connect_reporting(addr, identity, credential, stopped, |_| {})
    }

    pub fn connect_reporting(
        addr: SocketAddr,
        identity: ConnectionIdentity<'_>,
        credential: Credential<'_>,
        stopped: impl Fn() -> bool,
        notice: impl FnMut(&str),
    ) -> Result<Self> {
        let bind_addr = if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind_addr).context(HostUnreachable)?;
        socket.connect(addr).context(HostUnreachable)?;
        Self::connect_direct_socket(socket, identity, credential, stopped, notice)
    }

    pub(super) fn connect_direct_socket(
        socket: UdpSocket,
        identity: ConnectionIdentity<'_>,
        credential: Credential<'_>,
        stopped: impl Fn() -> bool,
        notice: impl FnMut(&str),
    ) -> Result<Self> {
        socket.set_read_timeout(Some(RECEIVE_WAIT))?;
        Self::connect_path(DatagramPath::Direct(socket), identity, credential, stopped, notice)
    }

    pub fn connect_relayed(
        relay: TurnRelay,
        identity: ConnectionIdentity<'_>,
        credential: Credential<'_>,
        stopped: impl Fn() -> bool,
        notice: impl FnMut(&str),
    ) -> Result<Self> {
        ensure!(identity.pinned_host_identity.is_some(), "中继连接需要已配对的完整电脑身份");
        Self::connect_path(DatagramPath::Relay(Box::new(relay)), identity, credential, stopped, notice)
    }

    fn connect_path(
        mut path: DatagramPath,
        identity: ConnectionIdentity<'_>,
        credential: Credential<'_>,
        stopped: impl Fn() -> bool,
        mut notice: impl FnMut(&str),
    ) -> Result<Self> {
        let handshake = ClientHandshake::new(
            identity.client_id.to_owned(),
            identity.client_name.to_owned(),
            identity.platform.to_owned(),
        )?;
        let mut buffer = [0; 4096];
        let mut next_send = Instant::now();
        let deadline = next_send + HANDSHAKE_LIMIT;
        let mut transport = loop {
            ensure!(!stopped(), "连接已取消");
            let now = Instant::now();
            if now >= deadline {
                return Err(HostUnreachable.into());
            }
            if now >= next_send {
                path.send(handshake.datagram()).context(HostUnreachable)?;
                next_send = now + Duration::from_millis(240);
            }
            if let Some(len) = path.recv(&mut buffer).context(HostUnreachable)? {
                if let Ok(transport) = handshake.accept(&buffer[..len]) {
                    break transport;
                }
            }
        };
        transport.verify_fingerprint(identity.host_fingerprint)?;
        if let Some(expected) = identity.pinned_host_identity {
            ensure!(
                transport.host_identity() == expected,
                "电脑端配对身份已变更，请在被控端核对"
            );
        }
        let (pin, auth_token) = match credential {
            Credential::Pin(value) => (Some(value.to_owned()), None),
            Credential::Token(value) => (None, Some(value.to_owned())),
        };
        transport.queue_control(
            ControlMsgType::AuthRequest,
            &AuthRequest {
                pin,
                auth_token,
                client_ed25519_pub_b64: None,
                relay_uses_stream: matches!(&path, DatagramPath::Relay(relay) if relay.uses_stream()).then_some(true),
            },
        )?;

        let mut deadline = Instant::now() + HANDSHAKE_LIMIT;
        let mut waiting_for_owner = false;
        let mut allow_input = true;
        let mut privacy_mode = None;
        let pair: AuthResponse = 'waiting: loop {
            if stopped() {
                if waiting_for_owner {
                    let _ = transport.queue_control(ControlMsgType::Disconnect, &serde_json::json!({}));
                    let _ = flush(&mut path, &mut transport);
                }
                bail!("连接已取消");
            }
            ensure!(Instant::now() < deadline, "等待电脑端授权超时");
            flush(&mut path, &mut transport)?;
            if let Some(len) = path.recv(&mut buffer)? {
                let packet = transport.receive(&buffer[..len])?;
                if let Some(ClientPacket::Channel(UdpChannel::SessionClose, payload)) = &packet {
                    ensure!(payload.as_slice() != SESSION_CLOSE_SHARING_STOPPED, "机主已停止屏幕共享");
                }
                if let Some(ClientPacket::Control(messages)) = packet {
                    let mut pair = None;
                    for (kind, payload) in messages {
                        match kind {
                            ControlMsgType::AuthResponse => {
                                pair = Some(serde_json::from_slice::<AuthResponse>(&payload)?);
                            }
                            ControlMsgType::HostStateSync => {
                                let state: HostStateSync = serde_json::from_slice(&payload)?;
                                allow_input = state.allow_input_control;
                                privacy_mode = Some(state.privacy_mode);
                            }
                            ControlMsgType::HostNotice if !waiting_for_owner => {
                                let message: HostNoticeMsg = serde_json::from_slice(&payload)?;
                                if message.code == "ASSIST_PENDING" {
                                    waiting_for_owner = true;
                                    allow_input = false;
                                    deadline = Instant::now() + Duration::from_secs(45);
                                    notice(&message.message);
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(pair) = pair {
                        break 'waiting pair;
                    }
                }
            }
        };
        if !pair.ok {
            let message = pair.error.as_deref().unwrap_or("电脑端拒绝了配对");
            bail!("{message}");
        }
        ensure!(
            pair.session_id == transport.host().session_id,
            "授权会话编号不匹配"
        );
        let now = Instant::now();
        Ok(Self {
            path,
            transport,
            buffer,
            pair,
            allow_input,
            privacy_mode,
            pcm_audio_requested: false,
            last_audio_frame: None,
            video: VideoReceiver::default(),
            stream_started: false,
            first_frame: false,
            ended: false,
            opened_at: now,
            last_received: now,
            next_ping: now,
            next_keyframe_request: now,
        })
    }

    pub fn host_name(&self) -> &str {
        &self.transport.host().host_name
    }

    pub fn host_identity(&self) -> [u8; 32] {
        self.transport.host_identity()
    }

    pub fn host_device_code(&self) -> Option<&str> {
        let code = self.transport.host().device_code.as_str();
        (code.len() == 9 && code.bytes().all(|byte| byte.is_ascii_digit())).then_some(code)
    }

    pub fn using_relay(&self) -> bool {
        matches!(self.path, DatagramPath::Relay(_))
    }

    pub fn pairing_token(&self) -> Option<&str> {
        self.pair.auth_token.as_deref()
    }

    pub fn allow_input(&self) -> bool {
        self.allow_input
    }

    pub fn start(&mut self, width: u32, height: u32, fps: u32) -> Result<()> {
        self.start_with_audio(width, height, fps, false)
    }

    pub fn start_with_audio(&mut self, width: u32, height: u32, fps: u32, pcm_audio: bool) -> Result<()> {
        self.pcm_audio_requested = pcm_audio;
        let request = StartStreamRequest {
            display_index: self
                .pair
                .displays
                .iter()
                .find(|d| d.primary)
                .or_else(|| self.pair.displays.first())
                .map_or(0, |d| d.index),
            codec: "h264".into(),
            width,
            height,
            fps,
            bitrate_kbps: if fps > 30 { 10_000 } else { 5_000 },
            audio_codec: if pcm_audio { "pcm" } else { "none" }.into(),
            fec_enabled: true,
            full_range_sdr: false,
            hdr10: Some(false),
            yuv444: Some(false),
            hardware_cursor: false,
            sdr_420_only: true,
            capture_hwnd: None,
        };
        self.opened_at = Instant::now();
        self.transport
            .queue_control(ControlMsgType::StartStream, &request)
    }

    pub fn supports_window_capture(&self) -> bool {
        self.transport.host().capabilities.supports_window_capture
    }

    pub fn privacy_mode(&self) -> Option<&str> {
        self.privacy_mode.as_deref()
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn pcm_audio_requested(&self) -> bool {
        self.pcm_audio_requested
    }

    pub fn displays(&self) -> &[DisplayInfo] {
        &self.pair.displays
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn change_display(&mut self, index: u32) -> Result<()> {
        ensure!(self.displays().iter().any(|display| display.index == index), "电脑端没有此显示器");
        self.transport.queue_control(ControlMsgType::UpdateStreamConfig, &UpdateStreamConfig {
            display_index: Some(index),
            bitrate_kbps: None,
            fps: None,
            width: None,
            height: None,
            codec: None,
            hdr10: None,
            yuv444: None,
        })
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn send_clipboard(&mut self, text: String) -> Result<()> {
        ensure!(self.allow_input && !text.is_empty() && text.len() <= 4096, "当前无法发送剪贴板");
        self.transport.queue_control(ControlMsgType::ClipboardSync, &ClipboardSync { text })
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn change_quality(&mut self, width: u32, height: u32, fps: u32) -> Result<()> {
        self.transport.queue_control(ControlMsgType::UpdateStreamConfig, &UpdateStreamConfig {
            display_index: None,
            bitrate_kbps: Some(if fps > 30 { 10_000 } else { 5_000 }),
            fps: Some(fps),
            width: Some(width),
            height: Some(height),
            codec: None,
            hdr10: None,
            yuv444: None,
        })
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn change_privacy(&mut self, enabled: bool) -> Result<()> {
        ensure!(self.allow_input, "当前为仅观看模式");
        self.transport.queue_control(
            ControlMsgType::PrivacyModeUpdate,
            &PrivacyModeMsg { mode: if enabled { "black" } else { "off" }.into() },
        )
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn request_capture_windows(&mut self) -> Result<()> {
        ensure!(self.supports_window_capture(), "当前电脑不支持窗口采集");
        self.transport.queue_control(ControlMsgType::WindowListReq, &serde_json::json!({}))
    }

    #[cfg(feature = "controller-wan")]
    pub(super) fn select_capture_window(&mut self, hwnd: Option<u64>) -> Result<()> {
        ensure!(self.supports_window_capture(), "当前电脑不支持窗口采集");
        self.transport.queue_control(ControlMsgType::SelectCaptureWindow, &SelectCaptureWindow { hwnd })
    }

    pub fn send_input(&mut self, events: &[InputEvent]) -> Result<()> {
        if self.stream_started && self.first_frame {
            if self.allow_input {
                self.transport.queue_input(events)?;
            } else {
                let releases = events
                    .iter()
                    .filter(|event| event.is_release())
                    .cloned()
                    .collect::<Vec<_>>();
                self.transport.queue_input(&releases)?;
            }
        }
        Ok(())
    }

    pub fn move_pointer(&mut self, x: u16, y: u16) -> Result<()> {
        if self.stream_started && self.first_frame && self.allow_input {
            let payload = crate::media::encode_input_batch(&[InputEvent::MouseMoveAbs {
                x_norm: x,
                y_norm: y,
            }]);
            let packet = self.transport.seal(UdpChannel::Input, &payload)?;
            self.path.send(&packet)?;
        }
        Ok(())
    }

    pub fn request_decoder_reset(&mut self) {
        self.video.reset_decoder();
        self.next_keyframe_request = Instant::now();
    }

    pub fn poll(&mut self) -> Result<Vec<StreamEvent>> {
        if self.ended {
            return Ok(Vec::new());
        }
        let now = Instant::now();
        let mut result = Vec::new();
        if !self.first_frame && now.duration_since(self.opened_at) >= FIRST_FRAME_LIMIT {
            return Ok(vec![StreamEvent::FirstFrameTimeout]);
        }
        if now.duration_since(self.last_received) >= LINK_LIMIT {
            return Ok(vec![StreamEvent::LinkLost]);
        }
        if now >= self.next_ping && self.transport.control_pending() < 8 {
            let value = now.duration_since(self.opened_at).as_micros() as u64;
            self.transport.queue_control(
                ControlMsgType::Ping,
                &PingPong {
                    client_ts_us: value,
                    server_ts_us: 0,
                },
            )?;
            self.next_ping = now + Duration::from_millis(700);
        }
        if self.stream_started && self.video.needs_keyframe() && now >= self.next_keyframe_request {
            let request = self.transport.seal(UdpChannel::KeyframeReq, &[])?;
            self.path.send(&request)?;
            self.next_keyframe_request = now + Duration::from_millis(350);
        }
        flush(&mut self.path, &mut self.transport)?;
        if let Some(len) = self.path.recv(&mut self.buffer)? {
            if let Some(packet) = self.transport.receive(&self.buffer[..len])? {
                self.last_received = Instant::now();
                match packet {
                    ClientPacket::Control(messages) => {
                        for (kind, payload) in messages {
                            self.on_control(kind, &payload, &mut result)?;
                            if self.ended {
                                return Ok(result);
                            }
                        }
                    }
                    ClientPacket::Channel(UdpChannel::SessionClose, payload)
                        if payload == SESSION_CLOSE_SHARING_STOPPED =>
                    {
                        self.end_remote_session();
                        return Ok(vec![StreamEvent::SharingStopped]);
                    }
                    ClientPacket::Channel(UdpChannel::Video, payload) if self.stream_started => {
                        if let Ok(shard) = VideoShard::decode(&payload) {
                            self.video.push(shard, self.last_received);
                        }
                    }
                    ClientPacket::Channel(UdpChannel::Audio, payload)
                        if self.stream_started && self.pcm_audio_requested =>
                    {
                        if let Ok(packet) = AudioPacket::decode(&payload) {
                            let newer = self.last_audio_frame.map_or(true, |last| {
                                let delta = packet.frame_id.wrapping_sub(last);
                                delta != 0 && delta < (1 << 31)
                            });
                            if newer && packet.codec == AudioCodecId::PcmS16Le && packet.channels == 2
                                && packet.sample_rate == 48_000 && !packet.data.is_empty()
                                && packet.data.len() == usize::from(packet.sample_count) * 4
                            {
                                self.last_audio_frame = Some(packet.frame_id);
                                result.push(StreamEvent::Audio(packet));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for frame in self.video.drain(Instant::now()) {
            self.first_frame = true;
            result.push(StreamEvent::Frame(frame));
        }
        Ok(result)
    }

    fn on_control(
        &mut self,
        kind: ControlMsgType,
        payload: &[u8],
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        match kind {
            ControlMsgType::StreamStarted => {
                let ready: StreamStartedResponse = serde_json::from_slice(payload)?;
                ensure!(
                    !ready.yuv444,
                    "电脑端发送了真彩 4:4:4。请在电脑端关闭「文字超清锐利模式」后重连"
                );
                ensure!(
                    ready.codec == "h264" && !ready.hdr10,
                    "电脑端回报了当前客户端未支持的画面格式"
                );
                if let Some(first) = ready.first_video_frame_id {
                    self.video.start_format(first);
                    self.next_keyframe_request = Instant::now();
                }
                self.stream_started = true;
                events.push(StreamEvent::Started(ready));
            }
            ControlMsgType::HostStateSync => {
                let state: HostStateSync = serde_json::from_slice(payload)?;
                self.allow_input = state.allow_input_control;
                events.push(StreamEvent::InputPermission(self.allow_input));
                self.privacy_mode = Some(state.privacy_mode.clone());
                events.push(StreamEvent::PrivacyState(state.privacy_mode));
            }
            ControlMsgType::ClipboardSync => {
                if let Ok(clipboard) = serde_json::from_slice::<ClipboardSync>(payload) {
                    if !clipboard.text.is_empty() {
                        events.push(StreamEvent::Clipboard(clipboard.text));
                    }
                }
            }
            ControlMsgType::WindowListResp => {
                if self.supports_window_capture() {
                    if let Ok(windows) = serde_json::from_slice(payload) {
                        events.push(StreamEvent::CaptureWindows(windows));
                    }
                }
            }
            ControlMsgType::HostNotice => {
                let notice: HostNoticeMsg = serde_json::from_slice(payload)?;
                events.push(StreamEvent::Notice(notice.message));
            }
            ControlMsgType::Pong => {
                let pong: PingPong = serde_json::from_slice(payload)?;
                let since_start = self.opened_at.elapsed().as_micros() as u64;
                if let Some(us) = since_start.checked_sub(pong.client_ts_us) {
                    events.push(StreamEvent::Rtt(Duration::from_micros(us)));
                }
            }
            ControlMsgType::Disconnect => {
                self.end_remote_session();
                events.push(StreamEvent::HostClosed);
            }
            _ => {}
        }
        Ok(())
    }

    fn end_remote_session(&mut self) {
        self.ended = true;
        self.stream_started = false;
        self.allow_input = false;
        self.video = VideoReceiver::default();
    }

    pub fn close(mut self) -> Result<CloseOutcome> {
        let confirmed = self.pair.session_close_confirmation;
        let mut next_send = Instant::now();
        let deadline = next_send
            + if confirmed {
                Duration::from_millis(1800)
            } else {
                Duration::from_millis(500)
            };
        if !confirmed {
            self.transport
                .queue_control(ControlMsgType::Disconnect, &serde_json::json!({}))?;
        }
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(CloseOutcome::Unconfirmed);
            }
            if confirmed && now >= next_send {
                let request = self
                    .transport
                    .seal(UdpChannel::SessionClose, &SESSION_CLOSE_REQUEST)?;
                self.path.send(&request)?;
                next_send = now + Duration::from_millis(150);
            } else if !confirmed {
                flush(&mut self.path, &mut self.transport)?;
            }
            if let Some(len) = self.path.recv(&mut self.buffer)? {
                if let Some(ClientPacket::Channel(UdpChannel::SessionClose, payload)) =
                    self.transport.receive(&self.buffer[..len])?
                {
                    if confirmed && Instant::now() < deadline {
                        if payload == SESSION_CLOSE_CONFIRMED {
                            return Ok(CloseOutcome::Confirmed);
                        }
                        if payload == SESSION_CLOSE_AUDIO_RESTORE_FAILED {
                            return Ok(CloseOutcome::AudioRestoreFailed);
                        }
                    }
                }
            }
        }
    }
}

fn flush(path: &mut DatagramPath, transport: &mut ClientTransport) -> Result<()> {
    for datagram in transport.poll_control(Instant::now())? {
        path.send(&datagram)?;
    }
    Ok(())
}
