//! LAN host for an explicitly approved mobile screen assistance session.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;

use crate::arq::{ArqPacket, ArqStreamEngine, STREAM_CONTROL};
use crate::control::{
    decode_control_payload, encode_control_payload, AuthRequest, AuthResponse, ClientHello,
    ControlMsgType, DisplayInfo, HostCapabilities, HostNoticeMsg, HostStateSync, PingPong,
    ServerHello, StreamStartedResponse,
};
use crate::crypto::{
    random_bytes, EphemeralKeyPair, HostIdentity, ReplayWindow, SessionCipher, DIRECTION_C2S,
    DIRECTION_S2C,
};
use crate::media::{
    build_plain_udp_packet, decode_input_batch, open_udp_packet, packetize_video_frame,
    seal_udp_packet, InputEvent, UdpChannel, UdpEnvelopeHeader, VideoCodecId,
    SESSION_CLOSE_CONFIRMED, SESSION_CLOSE_REQUEST, SESSION_CLOSE_SHARING_STOPPED, UDP_HEADER_LEN,
};
use crate::{MAX_UDP_DATAGRAM, MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};

pub mod udp;

pub type Datagram = (SocketAddr, Vec<u8>);

#[derive(Debug)]
pub enum AssistEvent {
    Request { name: String, session_id: u32 },
    RequestEnded { session_id: u32 },
    Started,
    Keyframe,
    Input(Vec<InputEvent>),
    Ended,
}

struct Connection {
    peer: SocketAddr,
    id: u32,
    cipher: SessionCipher,
    control: ArqStreamEngine,
    incoming: HashMap<u8, ReplayWindow>,
    outgoing: HashMap<u8, u64>,
    ephemeral: [u8; 32],
    offer: Vec<u8>,
    name: String,
    expires: Instant,
    pin_verified: bool,
    watching: bool,
    controlling: bool,
    started: bool,
    next_format: Option<StreamStartedResponse>,
    format_ack: Option<u32>,
    needs_format_keyframe: bool,
    last_video_frame: Option<u32>,
}

impl Connection {
    fn queue(&mut self, kind: ControlMsgType, body: &impl Serialize) -> Result<()> {
        if self.control.pending_count() + self.control.in_flight_count() < 32 {
            self.control
                .queue_message(&encode_control_payload(kind, body)?);
        }
        Ok(())
    }

    fn send(&mut self, channel: UdpChannel, payload: &[u8]) -> Result<Datagram> {
        let seq = self.outgoing.entry(channel as u8).or_insert(1);
        let datagram =
            seal_udp_packet(&self.cipher, DIRECTION_S2C, self.id, channel, *seq, payload)?;
        *seq = seq
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("协助会话序号已用尽"))?;
        Ok((self.peer, datagram))
    }

    fn receive(&mut self, datagram: &[u8]) -> Option<(UdpChannel, Vec<u8>)> {
        let (header, body) = open_udp_packet(&self.cipher, DIRECTION_C2S, datagram).ok()?;
        if header.session_id != self.id
            || !self
                .incoming
                .entry(header.channel as u8)
                .or_default()
                .check_and_accept(header.seq)
        {
            return None;
        }
        Some((header.channel, body))
    }

    fn flush(&mut self, now: Instant) -> Result<Vec<Datagram>> {
        if self.format_ack.is_none() && self.control.pending_count() + self.control.in_flight_count() < 32 {
            if let Some(format) = self.next_format.take() {
                let payload = encode_control_payload(ControlMsgType::StreamStarted, &format)?;
                self.control.queue_message(&payload);
                self.format_ack = self.control.last_pending_sequence();
            }
        }
        self.control
            .poll_transmit(now)
            .into_iter()
            .map(|packet| self.send(UdpChannel::ReliableControl, &packet.encode()))
            .collect()
    }

    fn announce_format(&mut self, width: u32, height: u32) {
        let first = self.last_video_frame.map_or(1, |last| last.wrapping_add(1));
        self.next_format = Some(stream_ready(width, height, first));
        self.needs_format_keyframe = true;
    }

    fn format_pending(&self) -> bool {
        self.next_format.is_some() || self.format_ack.is_some()
    }
}

pub struct AssistHost {
    identity: HostIdentity,
    name: String,
    pin: String,
    pin_expires: Instant,
    invalid_attempts: u8,
    input_supported: bool,
    width: u32,
    height: u32,
    pending: Option<Connection>,
    active: Option<Connection>,
    rejected: Option<Connection>,
}

impl AssistHost {
    pub fn new(identity: HostIdentity, name: String, input_supported: bool, now: Instant) -> Self {
        let pin = u32::from_le_bytes(random_bytes()) % 1_000_000;
        Self {
            identity,
            name,
            pin: format!("{pin:06}"),
            pin_expires: now + Duration::from_secs(120),
            invalid_attempts: 0,
            input_supported,
            width: 720,
            height: 1280,
            pending: None,
            active: None,
            rejected: None,
        }
    }

    pub fn pin(&self) -> &str {
        &self.pin
    }

    pub fn fingerprint(&self) -> String {
        self.identity.fingerprint()
    }

    pub fn set_video_size(&mut self, width: u32, height: u32) -> Result<()> {
        ensure!(
            width > 0 && height > 0 && width <= 3840 && height <= 3840,
            "协助画面尺寸无效"
        );
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            if let Some(active) = &mut self.active {
                if active.started {
                    active.announce_format(width, height);
                }
            }
        }
        Ok(())
    }

    pub fn approve(
        &mut self,
        session_id: u32,
        allow_input: bool,
        now: Instant,
    ) -> Result<Option<Vec<Datagram>>> {
        let Some(candidate) = self.pending.as_ref() else {
            return Ok(None);
        };
        if candidate.id != session_id || !candidate.pin_verified || now >= candidate.expires {
            return Ok(None);
        }
        let mut client = self.pending.take().unwrap();
        client.watching = true;
        client.controlling = self.input_supported && allow_input;
        client.expires = now + Duration::from_secs(8);
        client.queue(
            ControlMsgType::AuthResponse,
            &auth_response(client.id, Some((self.width, self.height))),
        )?;
        client.queue(
            ControlMsgType::HostStateSync,
            &host_state(client.controlling),
        )?;
        let bytes = client.flush(now)?;
        self.active = Some(client);
        self.pin_expires = now;
        Ok(Some(bytes))
    }

    pub fn deny(&mut self, session_id: u32, now: Instant) -> Result<Option<Vec<Datagram>>> {
        if !self
            .pending
            .as_ref()
            .is_some_and(|candidate| candidate.id == session_id && candidate.pin_verified && now < candidate.expires)
        {
            return Ok(None);
        }
        let candidate = self.pending.take().unwrap();
        self.reject(candidate, now, false).map(Some)
    }

    fn reject(&mut self, mut candidate: Connection, now: Instant, timed_out: bool) -> Result<Vec<Datagram>> {
        let mut message = auth_response(candidate.id, None);
        if timed_out {
            message.error_code = Some("ERR_ASSIST_TIMEOUT".into());
            message.error = Some("等待机主允许观看超时".into());
        }
        candidate.expires = now + Duration::from_secs(4);
        candidate.queue(ControlMsgType::AuthResponse, &message)?;
        let packets = candidate.flush(now)?;
        self.rejected = Some(candidate);
        Ok(packets)
    }

    pub fn set_input_allowed(&mut self, allowed: bool, now: Instant) -> Result<Vec<Datagram>> {
        let Some(client) = self.active.as_mut() else {
            return Ok(Vec::new());
        };
        client.controlling = allowed && self.input_supported;
        client.queue(
            ControlMsgType::HostStateSync,
            &host_state(client.controlling),
        )?;
        client.flush(now)
    }

    pub fn stop(&mut self, now: Instant) -> Result<Vec<Datagram>> {
        self.pin_expires = now;
        let waiting = self.pending.take().filter(|client| client.pin_verified);
        self.rejected = None;
        let Some(mut client) = self.active.take().or(waiting) else {
            return Ok(Vec::new());
        };

        // Send outside ordered control so missing stream or auth data cannot
        // hold up shutdown. Copies retain one sequence for replay filtering.
        let stopped = client.send(UdpChannel::SessionClose, &SESSION_CLOSE_SHARING_STOPPED)?;
        let mut packets = vec![stopped.clone(), stopped.clone(), stopped];
        client.queue(ControlMsgType::Disconnect, &serde_json::json!({}))?;
        packets.extend(client.flush(now)?);
        Ok(packets)
    }

    pub fn receive(
        &mut self,
        peer: SocketAddr,
        datagram: &[u8],
        now: Instant,
    ) -> Result<(Vec<Datagram>, Vec<AssistEvent>)> {
        let mut bytes = Vec::new();
        let mut events = Vec::new();
        if datagram.len() > MAX_UDP_DATAGRAM {
            return Ok((bytes, events));
        }
        let Ok(header) = UdpEnvelopeHeader::from_bytes(datagram) else {
            return Ok((bytes, events));
        };
        if header.channel == UdpChannel::HandshakePlain {
            if let Some(offer) = self.offer(peer, datagram, now)? {
                bytes.push(offer);
            }
            return Ok((bytes, events));
        }
        if let Some(client) = self.rejected.as_mut().filter(|client| {
            header.channel == UdpChannel::ReliableControl
                && client.peer == peer && client.id == header.session_id && client.expires > now
        }) {
            if let Some((_, body)) = client.receive(datagram) {
                if let Ok(packet) = ArqPacket::decode(&body) {
                    if packet.stream_id == STREAM_CONTROL {
                        client.control.on_receive(packet);
                        bytes.extend(client.flush(now)?);
                    }
                }
            }
            return Ok((bytes, events));
        }
        let is_active = self
            .active
            .as_ref()
            .is_some_and(|client| client.id == header.session_id && client.peer == peer);
        let state = if is_active {
            &mut self.active
        } else {
            &mut self.pending
        };
        let Some(client) = state.as_mut().filter(|client| {
            client.peer == peer && client.id == header.session_id && client.expires > now
        }) else {
            return Ok((bytes, events));
        };
        let Some((channel, body)) = client.receive(datagram) else {
            return Ok((bytes, events));
        };
        let mut close = false;
        let mut rejected = false;
        if is_active {
            client.expires = now + Duration::from_secs(8);
        }
        match channel {
            UdpChannel::ReliableControl => {
                let Ok(packet) = ArqPacket::decode(&body) else {
                    return Ok((bytes, events));
                };
                if packet.stream_id != STREAM_CONTROL {
                    return Ok((bytes, events));
                }
                if client.format_ack.is_some_and(|sequence| packet.ack_seq >= sequence) {
                    client.format_ack = None;
                    if client.next_format.is_none() {
                        events.push(AssistEvent::Keyframe);
                    }
                }
                for message in client.control.on_receive(packet) {
                    let Ok((kind, body)) = decode_control_payload(&message) else {
                        continue;
                    };
                    match kind {
                        ControlMsgType::AuthRequest if !client.pin_verified => {
                            let request = serde_json::from_slice::<AuthRequest>(body).ok();
                            if self.invalid_attempts < 3
                                && now < self.pin_expires
                                && request.as_ref().and_then(|value| value.pin.as_deref())
                                    == Some(self.pin.as_str())
                            {
                                client.pin_verified = true;
                                client.expires = now + Duration::from_secs(45);
                                client.queue(
                                    ControlMsgType::HostNotice,
                                    &HostNoticeMsg {
                                        code: "ASSIST_PENDING".into(),
                                        message: "等待机主批准本次协助".into(),
                                    },
                                )?;
                                events.push(AssistEvent::Request {
                                    name: client.name.clone(),
                                    session_id: client.id,
                                });
                            } else {
                                self.invalid_attempts = self.invalid_attempts.saturating_add(1);
                                rejected = true;
                                close = true;
                            }
                        }
                        ControlMsgType::StartStream if client.watching => {
                            client.started = true;
                            client.announce_format(self.width, self.height);
                            events.push(AssistEvent::Started);
                        }
                        ControlMsgType::Ping if client.watching => {
                            if let Ok(ping) = serde_json::from_slice::<PingPong>(body) {
                                client.queue(ControlMsgType::Pong, &ping)?;
                            }
                        }
                        ControlMsgType::ReliableInput if client.started && client.controlling
                            && !client.format_pending() && !client.needs_format_keyframe => {
                            add_input(body, &mut events);
                        }
                        ControlMsgType::Disconnect => close = true,
                        _ => {}
                    }
                    if close {
                        break;
                    }
                }
                bytes.extend(client.flush(now)?);
            }
            UdpChannel::Input if client.started && client.controlling
                && !client.format_pending() && !client.needs_format_keyframe => {
                add_input(&body, &mut events)
            }
            UdpChannel::KeyframeReq if client.started && !client.format_pending() => {
                events.push(AssistEvent::Keyframe);
            }
            UdpChannel::SessionClose if client.watching && body == SESSION_CLOSE_REQUEST => {
                // The capture service stops as soon as it sees Ended. Duplicate the
                // receipt before closing the socket. The viewer accepts its sequence once.
                let receipt = client.send(UdpChannel::SessionClose, &SESSION_CLOSE_CONFIRMED)?;
                bytes.push(receipt.clone());
                bytes.push(receipt);
                close = true;
            }
            _ => {}
        }
        if close {
            let ended = state.take().unwrap();
            if is_active {
                events.push(AssistEvent::Ended);
            } else if rejected {
                bytes.extend(self.reject(ended, now, false)?);
            } else if ended.pin_verified {
                events.push(AssistEvent::RequestEnded { session_id: ended.id });
            }
        }
        Ok((bytes, events))
    }

    pub fn tick(&mut self, now: Instant) -> Result<(Vec<Datagram>, Vec<AssistEvent>)> {
        let mut datagrams = Vec::new();
        let mut events = Vec::new();
        if self
            .pending
            .as_ref()
            .is_some_and(|candidate| candidate.expires <= now)
        {
            let expired = self.pending.take().unwrap();
            if expired.pin_verified {
                events.push(AssistEvent::RequestEnded { session_id: expired.id });
                datagrams.extend(self.reject(expired, now, true)?);
            }
        }
        let expired = self
            .active
            .as_ref()
            .is_some_and(|client| client.expires <= now);
        if expired {
            self.active.take();
            events.push(AssistEvent::Ended);
        }
        if self.rejected.as_ref().is_some_and(|client| client.expires <= now) {
            self.rejected.take();
        }
        for client in self.pending.iter_mut().chain(self.active.iter_mut()).chain(self.rejected.iter_mut()) {
            datagrams.extend(client.flush(now)?);
        }
        Ok((datagrams, events))
    }

    pub fn video(
        &mut self,
        id: u32,
        timestamp: u64,
        key: bool,
        h264: &[u8],
    ) -> Result<Vec<Datagram>> {
        let Some(client) = self.active.as_mut().filter(|client| client.started) else {
            return Ok(Vec::new());
        };
        if client.format_pending() || (client.needs_format_keyframe && !key) {
            return Ok(Vec::new());
        }
        if client.last_video_frame.is_some_and(|last| {
            let distance = id.wrapping_sub(last);
            distance == 0 || distance >= (1 << 31)
        }) {
            return Ok(Vec::new());
        }
        ensure!(h264.len() <= 3 * 1024 * 1024, "协助视频帧过大");
        let packets = packetize_video_frame(id, timestamp, VideoCodecId::H264, key, 0, h264, true, 0.0)?
            .into_iter()
            .map(|shard| client.send(UdpChannel::Video, &shard.encode()))
            .collect::<Result<Vec<_>>>()?;
        client.last_video_frame = Some(id);
        client.needs_format_keyframe = false;
        Ok(packets)
    }

    fn offer(
        &mut self,
        peer: SocketAddr,
        datagram: &[u8],
        now: Instant,
    ) -> Result<Option<Datagram>> {
        if self.active.is_some() || now >= self.pin_expires || self.invalid_attempts >= 3 {
            return Ok(None);
        }
        let Ok((ControlMsgType::ClientHello, body)) =
            decode_control_payload(&datagram[UDP_HEADER_LEN..])
        else {
            return Ok(None);
        };
        let Ok(hello) = serde_json::from_slice::<ClientHello>(body) else {
            return Ok(None);
        };
        if hello.protocol_version < MIN_SUPPORTED_VERSION
            || hello.min_supported_version > PROTOCOL_VERSION
        {
            return Ok(None);
        }
        let Some(peer_key) = STANDARD
            .decode(&hello.ephemeral_pubkey_b64)
            .ok()
            .and_then(|value| <[u8; 32]>::try_from(value).ok())
        else {
            return Ok(None);
        };
        if let Some(pending) = self
            .pending
            .as_ref()
            .filter(|candidate| candidate.expires > now)
        {
            return Ok((pending.peer == peer && pending.ephemeral == peer_key)
                .then(|| (peer, pending.offer.clone())));
        }
        let key = EphemeralKeyPair::generate();
        let salt = random_bytes::<16>();
        let id = u32::from_le_bytes(random_bytes()).max(1);
        let reply = ServerHello {
            protocol_version: PROTOCOL_VERSION,
            min_supported_version: MIN_SUPPORTED_VERSION,
            compatible: true,
            incompatible_reason: None,
            host_id: self.identity.fingerprint(),
            device_code: String::new(),
            host_name: self.name.clone(),
            session_id: id,
            ephemeral_pubkey_b64: STANDARD.encode(key.public),
            salt_b64: STANDARD.encode(salt),
            identity_pubkey_b64: STANDARD.encode(self.identity.public_bytes()),
            handshake_sig_b64: STANDARD.encode(self.identity.sign_handshake(
                &peer_key,
                &key.public,
                &salt,
            )),
            pairing_required: true,
            capabilities: HostCapabilities {
                codecs: vec!["h264".into()],
                audio_codecs: Vec::new(),
                max_fps: 30,
                gpu_name: String::new(),
                supports_nvenc_zero_copy: false,
                supports_hdr10: false,
                supports_yuv444: false,
                supports_hardware_cursor: false,
                supports_window_capture: false,
                virtual_mic_ready: false,
                virtual_mic_name: None,
            },
        };
        let payload = encode_control_payload(ControlMsgType::ServerHello, &reply)?;
        let offer = build_plain_udp_packet(
            id,
            UdpChannel::HandshakePlain,
            u64::from(hello.nonce_id),
            &payload,
        );
        self.pending = Some(Connection {
            peer,
            id,
            cipher: SessionCipher::new(&key.derive_session_key(&peer_key, &salt)?),
            control: ArqStreamEngine::new(STREAM_CONTROL),
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
            ephemeral: peer_key,
            offer: offer.clone(),
            name: hello.client_name.chars().take(60).collect(),
            expires: now + Duration::from_secs(6),
            pin_verified: false,
            watching: false,
            controlling: false,
            started: false,
            next_format: None,
            format_ack: None,
            needs_format_keyframe: false,
            last_video_frame: None,
        });
        Ok(Some((peer, offer)))
    }
}

fn add_input(body: &[u8], events: &mut Vec<AssistEvent>) {
    if let Ok(decoded) = decode_input_batch(body) {
        let allowed: Vec<_> = decoded
            .into_iter()
            .filter(|event| {
                matches!(
                    event,
                    InputEvent::MouseMoveAbs { .. }
                | InputEvent::MouseMoveRel { .. }
                        | InputEvent::MouseButton { .. }
                        | InputEvent::MouseWheel { .. }
                | InputEvent::TouchContact { .. }
                )
            })
            .take(32)
            .collect();
        if !allowed.is_empty() {
            events.push(AssistEvent::Input(allowed));
        }
    }
}

fn auth_response(id: u32, size: Option<(u32, u32)>) -> AuthResponse {
    let displays = size
        .map(|(width, height)| DisplayInfo {
            index: 0,
            name: "移动设备".into(),
            width,
            height,
            refresh_hz: 30,
            primary: true,
        })
        .into_iter()
        .collect();
    AuthResponse {
        ok: size.is_some(),
        auth_token: None,
        session_id: id,
        displays,
        error_code: size.is_none().then(|| "ERR_ASSIST_DENIED".into()),
        error: size.is_none().then(|| "协助请求未获得授权".into()),
        retry_after_s: None,
        session_close_confirmation: true,
        mic_uplink_status: false,
        terminal_status: false,
    }
}

fn host_state(input: bool) -> HostStateSync {
    HostStateSync {
        privacy_mode: "off".into(),
        host_mute_enabled: false,
        audio_enabled: false,
        allow_input_control: input,
        mic_passthrough: false,
        virtual_mic_ready: false,
        virtual_mic_name: None,
        file_save_dir: String::new(),
    }
}

fn stream_ready(width: u32, height: u32, first: u32) -> StreamStartedResponse {
    StreamStartedResponse {
        width,
        height,
        fps: 30,
        codec: "h264".into(),
        audio_codec: "none".into(),
        sample_rate: 0,
        channels: 0,
        encoder_name: String::new(),
        full_range: false,
        hdr10: false,
        yuv444: false,
        native_width: width,
        native_height: height,
        first_video_frame_id: Some(first),
        desktop_hdr_enabled: None,
        capture_hwnd: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ClientHandshake, ClientPacket, ClientTransport};
    use crate::media::encode_input_batch;

    fn read(host_packets: Vec<Datagram>, client: &mut ClientTransport) -> Vec<ControlMsgType> {
        let mut kinds = Vec::new();
        for (_, bytes) in host_packets {
            if let Some(ClientPacket::Control(messages)) = client.receive(&bytes).unwrap() {
                kinds.extend(messages.into_iter().map(|(kind, _)| kind));
            }
        }
        kinds
    }

    fn pair(host: &mut AssistHost, peer: SocketAddr, now: Instant) -> (ClientTransport, u32) {
        let hello =
            ClientHandshake::new("test-assistant".into(), "Helper".into(), "windows".into())
                .unwrap();
        let (offer, _) = host.receive(peer, hello.datagram(), now).unwrap();
        let mut client = hello.accept(&offer[0].1).unwrap();
        client.verify_fingerprint(&host.fingerprint()).unwrap();
        client
            .queue_control(
                ControlMsgType::AuthRequest,
                &AuthRequest {
                    pin: Some(host.pin().into()),
                    auth_token: None,
                    client_ed25519_pub_b64: None,
                    relay_uses_stream: None,
                },
            )
            .unwrap();
        let packet = client.poll_control(now).unwrap().pop().unwrap();
        let (reply, events) = host.receive(peer, &packet, now).unwrap();
        assert_eq!(read(reply, &mut client), [ControlMsgType::HostNotice]);
        let AssistEvent::Request { session_id, .. } = events[0] else {
            panic!("missing owner consent request")
        };
        (client, session_id)
    }

    fn start(client: &mut ClientTransport, host: &mut AssistHost, peer: SocketAddr, now: Instant) {
        client
            .queue_control(ControlMsgType::StartStream, &serde_json::json!({}))
            .unwrap();
        for packet in client.poll_control(now).unwrap() {
            let (reply, _) = host.receive(peer, &packet, now).unwrap();
            read(reply, client);
        }
        acknowledge(client, host, peer, now);
    }

    fn acknowledge(client: &mut ClientTransport, host: &mut AssistHost, peer: SocketAddr, now: Instant) {
        for packet in client.poll_control(now).unwrap() {
            let (reply, _) = host.receive(peer, &packet, now).unwrap();
            read(reply, client);
        }
    }

    fn pointer(client: &mut ClientTransport, x: u16) -> Vec<u8> {
        client
            .seal(
                UdpChannel::Input,
                &encode_input_batch(&[
                    InputEvent::MouseMoveAbs {
                        x_norm: x,
                        y_norm: 10,
                    },
                    InputEvent::UnicodeText {
                        text: "scheme scope test".into(),
                    },
                ]),
            )
            .unwrap()
    }

    #[test]
    fn owner_controls_viewing_and_input_independently() {
        let now = Instant::now();
        let peer = "127.0.0.1:18000".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test phone".into(), true, now);
        let (mut client, id) = pair(&mut host, peer, now);
        assert!(host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
        assert!(host
            .receive(peer, &pointer(&mut client, 120), now)
            .unwrap()
            .1
            .is_empty());
        assert!(host
            .approve(id.wrapping_add(1), true, now)
            .unwrap()
            .is_none());
        let approval = host.approve(id, false, now).unwrap().unwrap();
        assert_eq!(
            read(approval, &mut client),
            [ControlMsgType::AuthResponse, ControlMsgType::HostStateSync]
        );
        start(&mut client, &mut host, peer, now);

        assert!(!host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
        assert!(host
            .receive(peer, &pointer(&mut client, 120), now)
            .unwrap()
            .1
            .is_empty());
        read(host.set_input_allowed(true, now).unwrap(), &mut client);
        let input = pointer(&mut client, 120);
        let (_, events) = host.receive(peer, &input, now).unwrap();
        let AssistEvent::Input(actions) = &events[0] else {
            panic!("missing authorized pointer action")
        };
        assert_eq!(
            actions,
            &[InputEvent::MouseMoveAbs {
                x_norm: 120,
                y_norm: 10
            }]
        );
        assert!(host.receive(peer, &input, now).unwrap().1.is_empty());

        read(host.set_input_allowed(false, now).unwrap(), &mut client);
        assert!(host
            .receive(peer, &pointer(&mut client, 121), now)
            .unwrap()
            .1
            .is_empty());
        assert!(!host.video(2, 2, true, &[1, 2, 3]).unwrap().is_empty());
        read(host.stop(now).unwrap(), &mut client);
        assert!(host.video(3, 3, true, &[1, 2, 3]).unwrap().is_empty());
        assert!(host
            .receive(peer, &pointer(&mut client, 122), now)
            .unwrap()
            .1
            .is_empty());
    }

    #[test]
    fn screen_sharing_mode_never_accepts_control() {
        let now = Instant::now();
        let peer = "127.0.0.1:18001".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test tablet".into(), false, now);
        let (mut client, id) = pair(&mut host, peer, now);
        read(host.approve(id, true, now).unwrap().unwrap(), &mut client);
        start(&mut client, &mut host, peer, now);
        read(host.set_input_allowed(true, now).unwrap(), &mut client);
        assert!(host
            .receive(peer, &pointer(&mut client, 120), now)
            .unwrap()
            .1
            .is_empty());
        let (_, ended) = host.tick(now + Duration::from_secs(9)).unwrap();
        assert!(matches!(ended.as_slice(), [AssistEvent::Ended]));
        assert!(host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
    }

    #[test]
    fn expired_request_cannot_be_approved_and_lost_rejection_retries() {
        let now = Instant::now();
        let peer = "127.0.0.1:18002".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test phone".into(), true, now);
        let (mut client, id) = pair(&mut host, peer, now);
        let deadline = now + Duration::from_secs(45);
        assert!(host.approve(id, true, deadline).unwrap().is_none());
        let (dropped, events) = host.tick(deadline).unwrap();
        assert!(!dropped.is_empty());
        assert!(matches!(events.as_slice(), [AssistEvent::RequestEnded { session_id }] if *session_id == id));
        let (retry, events) = host.tick(deadline + Duration::from_secs(1)).unwrap();
        assert!(events.is_empty());
        let mut recorded = None;
        for (_, packet) in retry {
            if let Some(ClientPacket::Control(messages)) = client.receive(&packet).unwrap() {
                for (kind, payload) in messages {
                    if kind == ControlMsgType::AuthResponse {
                        recorded = Some(serde_json::from_slice::<AuthResponse>(&payload).unwrap());
                    }
                }
            }
        }
        let denial = recorded.expect("timed out request must receive a retried rejection");
        assert!(!denial.ok);
        assert_eq!(denial.error_code.as_deref(), Some("ERR_ASSIST_TIMEOUT"));
        assert!(host.deny(id, deadline).unwrap().is_none());
        assert!(host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
    }

    #[test]
    fn mobile_close_receipt_survives_one_loss_and_ends_once() {
        let now = Instant::now();
        let peer = "127.0.0.1:18003".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test phone".into(), true, now);
        let (mut client, id) = pair(&mut host, peer, now);
        read(host.approve(id, true, now).unwrap().unwrap(), &mut client);
        start(&mut client, &mut host, peer, now);
        let request = client.seal(UdpChannel::SessionClose, &SESSION_CLOSE_REQUEST).unwrap();
        let (receipts, events) = host.receive(peer, &request, now).unwrap();
        assert!(matches!(events.as_slice(), [AssistEvent::Ended]));
        assert_eq!(receipts.len(), 2);
        let remaining = &receipts[1].1;
        let response = client.receive(remaining).unwrap().unwrap();
        assert!(matches!(response, ClientPacket::Channel(UdpChannel::SessionClose, body) if body == SESSION_CLOSE_CONFIRMED));
        assert!(client.receive(remaining).unwrap().is_none());
        assert!(host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
        assert!(host.receive(peer, &pointer(&mut client, 90), now).unwrap().1.is_empty());
        assert!(host.receive(peer, &request, now).unwrap().1.is_empty());
    }

    #[test]
    fn owner_stop_survives_first_loss_and_missing_ordered_control() {
        let now = Instant::now();
        let peer = "127.0.0.1:18005".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test phone".into(), true, now);
        let (mut client, id) = pair(&mut host, peer, now);
        read(host.approve(id, true, now).unwrap().unwrap(), &mut client);
        start(&mut client, &mut host, peer, now);

        host.set_video_size(1280, 720).unwrap();
        let (missing_format, _) = host.tick(now).unwrap();
        assert!(!missing_format.is_empty());

        let stop = host.stop(now).unwrap();
        assert!(stop.len() >= 4);
        // Drop the first stop notice and the earlier format packet. A legacy
        // ordered disconnect alone cannot be delivered across that gap.
        assert!(matches!(client.receive(&stop[1].1).unwrap(),
            Some(ClientPacket::Channel(UdpChannel::SessionClose, body)) if body == SESSION_CLOSE_SHARING_STOPPED));
        assert!(client.receive(&stop[2].1).unwrap().is_none());
        assert!(!read(stop.into_iter().skip(3).collect(), &mut client).contains(&ControlMsgType::Disconnect));
        assert!(host.video(1, 1, true, &[1, 2, 3]).unwrap().is_empty());
        assert!(host.receive(peer, &pointer(&mut client, 122), now).unwrap().1.is_empty());
        assert!(host.stop(now).unwrap().is_empty());
    }

    #[test]
    fn owner_stop_notifies_pending_viewer_and_discards_approval() {
        let now = Instant::now();
        let peer = "127.0.0.1:18006".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test tablet".into(), false, now);
        let (mut client, id) = pair(&mut host, peer, now);

        let stop = host.stop(now).unwrap();
        assert!(matches!(client.receive(&stop[0].1).unwrap(),
            Some(ClientPacket::Channel(UdpChannel::SessionClose, body)) if body == SESSION_CLOSE_SHARING_STOPPED));
        assert!(host.approve(id, false, now).unwrap().is_none());
    }

    #[test]
    fn changed_format_waits_for_ordered_ack_and_drops_late_old_frames() {
        use crate::client::video::VideoReceiver;

        let now = Instant::now();
        let peer = "127.0.0.1:18004".parse().unwrap();
        let mut host = AssistHost::new(HostIdentity::generate(), "test tablet".into(), true, now);
        let (mut client, id) = pair(&mut host, peer, now);
        read(host.approve(id, true, now).unwrap().unwrap(), &mut client);
        start(&mut client, &mut host, peer, now);
        let old = host.video(10, 1, true, &[1; 2400]).unwrap();
        assert!(!old.is_empty());

        host.set_video_size(1280, 720).unwrap();
        let (lost_format, _) = host.tick(now).unwrap();
        assert!(!lost_format.is_empty());
        assert!(host.video(11, 2, true, &[2; 2400]).unwrap().is_empty());
        assert!(host.receive(peer, &pointer(&mut client, 99), now).unwrap().1.is_empty());

        let later = now + Duration::from_secs(1);
        let (retried_format, _) = host.tick(later).unwrap();
        let mut receiver = VideoReceiver::default();
        let mut changed = false;
        for (_, packet) in retried_format {
            if let Some(ClientPacket::Control(messages)) = client.receive(&packet).unwrap() {
                for (kind, body) in messages {
                    if kind == ControlMsgType::StreamStarted {
                        let format: StreamStartedResponse = serde_json::from_slice(&body).unwrap();
                        assert_eq!((format.width, format.height, format.first_video_frame_id), (1280, 720, Some(11)));
                        receiver.start_format(format.first_video_frame_id.unwrap());
                        changed = true;
                    }
                }
            }
        }
        assert!(changed);
        for (_, packet) in old {
            if let Some(ClientPacket::Channel(UdpChannel::Video, shard)) = client.receive(&packet).unwrap() {
                receiver.push(crate::media::VideoShard::decode(&shard).unwrap(), later);
            }
        }
        assert!(receiver.drain(later).is_empty());
        assert!(host.video(11, 2, true, &[2; 2400]).unwrap().is_empty());
        let format_sequence = host.active.as_ref().unwrap().format_ack.unwrap();
        let out_of_order_ack = ArqPacket {
            stream_id: STREAM_CONTROL,
            arq_flags: 0,
            msg_seq: 0,
            ack_seq: format_sequence - 2,
            ack_sack_mask: 1,
            payload: Vec::new(),
        };
        let packet = client.seal(UdpChannel::ReliableControl, &out_of_order_ack.encode()).unwrap();
        host.receive(peer, &packet, later).unwrap();
        assert!(host.video(11, 2, true, &[2; 2400]).unwrap().is_empty());

        acknowledge(&mut client, &mut host, peer, later);
        assert!(host.video(11, 2, false, &[2; 2400]).unwrap().is_empty());
        let fresh = host.video(12, 3, true, &[3; 2400]).unwrap();
        assert!(!fresh.is_empty());
        for (_, packet) in fresh {
            if let Some(ClientPacket::Channel(UdpChannel::Video, shard)) = client.receive(&packet).unwrap() {
                receiver.push(crate::media::VideoShard::decode(&shard).unwrap(), later);
            }
        }
        let frames = receiver.drain(later);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].id, 12);
        assert_eq!(frames[0].data, vec![3; 2400]);
        assert!(matches!(host.receive(peer, &pointer(&mut client, 100), later).unwrap().1.as_slice(), [AssistEvent::Input(_)]));
    }
}
