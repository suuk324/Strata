use anyhow::{anyhow, Result};

use crate::crypto::SessionCipher;
use crate::{MAX_VIDEO_SHARD_PAYLOAD, UDP_MAGIC};

pub const UDP_HEADER_LEN: usize = 16;
pub const VIDEO_SHARD_HEADER_LEN: usize = 24;

pub const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
pub const VIDEO_FLAG_PARITY: u8 = 0x02;
pub const VIDEO_FLAG_HDR10: u8 = 0x04;
pub const VIDEO_FLAG_YUV444: u8 = 0x08;
pub const VIDEO_FLAG_FULL_RANGE: u8 = 0x10;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UdpChannel {
    HandshakePlain = 0x00,
    ReliableControl = 0x01,
    Video = 0x10,
    Audio = 0x11,
    Input = 0x12,
    CursorPos = 0x13,
    NackBitmap = 0x14,
    KeyframeReq = 0x15,
    UdpPing = 0x16,
    UdpPong = 0x17,
    PunchProbe = 0x18,
    GamepadHaptics = 0x19,
    SessionClose = 0x1A,
    Microphone = 0x1B,
    ReliableBulk = 0x1C,
}

impl TryFrom<u8> for UdpChannel {
    type Error = anyhow::Error;
    fn try_from(v: u8) -> Result<Self> {
        match v {
            0x00 => Ok(Self::HandshakePlain),
            0x01 => Ok(Self::ReliableControl),
            0x10 => Ok(Self::Video),
            0x11 => Ok(Self::Audio),
            0x12 => Ok(Self::Input),
            0x13 => Ok(Self::CursorPos),
            0x14 => Ok(Self::NackBitmap),
            0x15 => Ok(Self::KeyframeReq),
            0x16 => Ok(Self::UdpPing),
            0x17 => Ok(Self::UdpPong),
            0x18 => Ok(Self::PunchProbe),
            0x19 => Ok(Self::GamepadHaptics),
            0x1A => Ok(Self::SessionClose),
            0x1B => Ok(Self::Microphone),
            0x1C => Ok(Self::ReliableBulk),
            _ => Err(anyhow!("unknown UDP channel: 0x{v:02x}")),
        }
    }
}

pub const SESSION_CLOSE_REQUEST: [u8; 1] = [1];
pub const SESSION_CLOSE_CONFIRMED: [u8; 1] = [2];
pub const SESSION_CLOSE_AUDIO_RESTORE_FAILED: [u8; 1] = [3];
pub const SESSION_CLOSE_SHARING_STOPPED: [u8; 1] = [4];

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodecId {
    H264 = 1,
    Hevc = 2,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodecId {
    PcmS16Le = 1,
    Opus = 2,
    ImaAdpcm = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdpEnvelopeHeader {
    pub session_id: u32,
    pub channel: UdpChannel,
    pub flags: u8,
    pub seq: u64,
}

impl UdpEnvelopeHeader {
    pub fn to_bytes(&self) -> [u8; UDP_HEADER_LEN] {
        let mut buf = [0u8; UDP_HEADER_LEN];
        buf[0..2].copy_from_slice(&UDP_MAGIC);
        buf[2..6].copy_from_slice(&self.session_id.to_le_bytes());
        buf[6] = self.channel as u8;
        buf[7] = self.flags;
        buf[8..16].copy_from_slice(&self.seq.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self> {
        if buf.len() < UDP_HEADER_LEN {
            return Err(anyhow!("UDP datagram shorter than 16-byte header"));
        }
        if buf[0..2] != UDP_MAGIC {
            return Err(anyhow!("invalid UDP magic"));
        }
        let session_id = u32::from_le_bytes(buf[2..6].try_into().unwrap());
        let channel = UdpChannel::try_from(buf[6])?;
        let flags = buf[7];
        let seq = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        Ok(Self {
            session_id,
            channel,
            flags,
            seq,
        })
    }
}

pub fn build_plain_udp_packet(
    session_id: u32,
    channel: UdpChannel,
    seq: u64,
    payload: &[u8],
) -> Vec<u8> {
    let hdr = UdpEnvelopeHeader {
        session_id,
        channel,
        flags: 0x00,
        seq,
    };
    let mut out = Vec::with_capacity(UDP_HEADER_LEN + payload.len());
    out.extend_from_slice(&hdr.to_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn seal_udp_packet(
    cipher: &SessionCipher,
    direction: u8,
    session_id: u32,
    channel: UdpChannel,
    seq: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let hdr = UdpEnvelopeHeader {
        session_id,
        channel,
        flags: 0x01,
        seq,
    };
    let hdr_bytes = hdr.to_bytes();
    let ct = cipher.encrypt(direction, channel as u8, seq, &hdr_bytes, plaintext)?;
    let mut out = Vec::with_capacity(UDP_HEADER_LEN + ct.len());
    out.extend_from_slice(&hdr_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn open_udp_packet(
    cipher: &SessionCipher,
    direction: u8,
    datagram: &[u8],
) -> Result<(UdpEnvelopeHeader, Vec<u8>)> {
    let hdr = UdpEnvelopeHeader::from_bytes(datagram)?;
    let aad = &datagram[..UDP_HEADER_LEN];
    let body = &datagram[UDP_HEADER_LEN..];
    if (hdr.flags & 0x01) == 0 {
        return Err(anyhow!("unencrypted packet rejected on encrypted channel"));
    }
    let pt = cipher.decrypt(direction, hdr.channel as u8, hdr.seq, aad, body)?;
    Ok((hdr, pt))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoShard {
    pub frame_id: u32,
    pub timestamp_us: u64,
    pub codec: VideoCodecId,
    pub frame_flags: u8,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub shard_index: u16,
    pub frame_byte_len: u32,
    pub data: Vec<u8>,
}

impl VideoShard {
    pub fn is_keyframe(&self) -> bool {
        (self.frame_flags & VIDEO_FLAG_KEYFRAME) != 0
    }
    pub fn is_parity(&self) -> bool {
        (self.frame_flags & VIDEO_FLAG_PARITY) != 0
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(VIDEO_SHARD_HEADER_LEN + self.data.len());
        buf.extend_from_slice(&self.frame_id.to_le_bytes());
        buf.extend_from_slice(&self.timestamp_us.to_le_bytes());
        buf.push(self.codec as u8);
        buf.push(self.frame_flags);
        buf.extend_from_slice(&self.data_shards.to_le_bytes());
        buf.extend_from_slice(&self.parity_shards.to_le_bytes());
        buf.extend_from_slice(&self.shard_index.to_le_bytes());
        buf.extend_from_slice(&self.frame_byte_len.to_le_bytes());
        buf.extend_from_slice(&self.data);
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < VIDEO_SHARD_HEADER_LEN {
            return Err(anyhow!("video shard too short"));
        }
        let frame_id = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let timestamp_us = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
        let codec = match bytes[12] {
            1 => VideoCodecId::H264,
            2 => VideoCodecId::Hevc,
            c => return Err(anyhow!("unknown video codec {c}")),
        };
        let frame_flags = bytes[13];
        let data_shards = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
        let parity_shards = u16::from_le_bytes(bytes[16..18].try_into().unwrap());
        let shard_index = u16::from_le_bytes(bytes[18..20].try_into().unwrap());
        let frame_byte_len = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        let data = bytes[24..].to_vec();
        Ok(Self {
            frame_id,
            timestamp_us,
            codec,
            frame_flags,
            data_shards,
            parity_shards,
            shard_index,
            frame_byte_len,
            data,
        })
    }
}

/// Splits an encoded video frame into IPv6-MTU-safe <=1100B data shards + RS parity shards.
#[allow(clippy::too_many_arguments)]
pub fn packetize_video_frame(
    frame_id: u32,
    timestamp_us: u64,
    codec: VideoCodecId,
    is_keyframe: bool,
    extra_flags: u8,
    frame_bytes: &[u8],
    fec_enabled: bool,
    loss_pct: f32,
) -> Result<Vec<VideoShard>> {
    if frame_bytes.is_empty() {
        return Ok(Vec::new());
    }
    let total_len = frame_bytes.len();
    let k = total_len.div_ceil(MAX_VIDEO_SHARD_PAYLOAD);
    let shard_len = total_len.div_ceil(k);
    let m = if fec_enabled {
        crate::fec::recommended_parity(k, is_keyframe, loss_pct)
    } else {
        0
    };

    let mut data_bufs: Vec<Vec<u8>> = Vec::with_capacity(k);
    for i in 0..k {
        let start = i * shard_len;
        let end = (start + shard_len).min(total_len);
        let mut buf = vec![0u8; shard_len];
        if start < total_len {
            buf[..(end - start)].copy_from_slice(&frame_bytes[start..end]);
        }
        data_bufs.push(buf);
    }

    let parity_bufs = if m > 0 {
        let refs: Vec<&[u8]> = data_bufs.iter().map(|v| v.as_slice()).collect();
        crate::fec::encode_parity(&refs, m)?
    } else {
        Vec::new()
    };

    let base_flags = (if is_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 }) | (extra_flags & !VIDEO_FLAG_PARITY);
    let mut shards = Vec::with_capacity(k + m);
    for (i, data) in data_bufs.into_iter().enumerate() {
        shards.push(VideoShard {
            frame_id,
            timestamp_us,
            codec,
            frame_flags: base_flags,
            data_shards: k as u16,
            parity_shards: m as u16,
            shard_index: i as u16,
            frame_byte_len: total_len as u32,
            data,
        });
    }
    for (p, data) in parity_bufs.into_iter().enumerate() {
        shards.push(VideoShard {
            frame_id,
            timestamp_us,
            codec,
            frame_flags: base_flags | VIDEO_FLAG_PARITY,
            data_shards: k as u16,
            parity_shards: m as u16,
            shard_index: (k + p) as u16,
            frame_byte_len: total_len as u32,
            data,
        });
    }
    Ok(shards)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket {
    pub frame_id: u32,
    pub timestamp_us: u64,
    pub codec: AudioCodecId,
    pub channels: u8,
    pub sample_rate: u32,
    pub sample_count: u16,
    pub data: Vec<u8>,
}

impl AudioPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(20 + self.data.len());
        buf.extend_from_slice(&self.frame_id.to_le_bytes());
        buf.extend_from_slice(&self.timestamp_us.to_le_bytes());
        buf.push(self.codec as u8);
        buf.push(self.channels);
        buf.extend_from_slice(&self.sample_rate.to_le_bytes());
        buf.extend_from_slice(&self.sample_count.to_le_bytes());
        buf.extend_from_slice(&self.data);
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 20 {
            return Err(anyhow!("audio packet too short"));
        }
        let frame_id = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let timestamp_us = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
        let codec = match bytes[12] {
            1 => AudioCodecId::PcmS16Le,
            2 => AudioCodecId::Opus,
            3 => AudioCodecId::ImaAdpcm,
            c => return Err(anyhow!("unknown audio codec {c}")),
        };
        let channels = bytes[13];
        let sample_rate = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
        let sample_count = u16::from_le_bytes(bytes[18..20].try_into().unwrap());
        Ok(Self {
            frame_id,
            timestamp_us,
            codec,
            channels,
            sample_rate,
            sample_count,
            data: bytes[20..].to_vec(),
        })
    }
}

/// 12-byte ultra-low-latency hardware cursor position update (`channel 0x13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPosPacket {
    pub cursor_seq: u32,
    pub shape_id: u32, // 0 = hidden
    pub x_norm: u16,
    pub y_norm: u16,
}

impl CursorPosPacket {
    pub fn encode(&self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..4].copy_from_slice(&self.cursor_seq.to_le_bytes());
        out[4..8].copy_from_slice(&self.shape_id.to_le_bytes());
        out[8..10].copy_from_slice(&self.x_norm.to_le_bytes());
        out[10..12].copy_from_slice(&self.y_norm.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 12 {
            return Err(anyhow!("CursorPosPacket shorter than 12 bytes"));
        }
        Ok(Self {
            cursor_seq: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            shape_id: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            x_norm: u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            y_norm: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
        })
    }
}

/// 14-byte selective NACK bitmap (`channel 0x14`) for sub-frame LAN shard retransmission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NackBitmapPacket {
    pub frame_id: u32,
    pub base_shard: u16,
    pub missing_mask: u64,
}

impl NackBitmapPacket {
    pub fn encode(&self) -> [u8; 14] {
        let mut out = [0u8; 14];
        out[0..4].copy_from_slice(&self.frame_id.to_le_bytes());
        out[4..6].copy_from_slice(&self.base_shard.to_le_bytes());
        out[6..14].copy_from_slice(&self.missing_mask.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 14 {
            return Err(anyhow!("NackBitmapPacket shorter than 14 bytes"));
        }
        Ok(Self {
            frame_id: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            base_shard: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            missing_mask: u64::from_le_bytes(bytes[6..14].try_into().unwrap()),
        })
    }
}

/// 2-byte dual-motor rumble command (`channel 0x19`, S->C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GamepadHapticsPacket {
    pub left_motor: u8,
    pub right_motor: u8,
}

impl GamepadHapticsPacket {
    pub fn encode(&self) -> [u8; 2] {
        [self.left_motor, self.right_motor]
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 2 {
            return Err(anyhow!("GamepadHapticsPacket shorter than 2 bytes"));
        }
        Ok(Self {
            left_motor: bytes[0],
            right_motor: bytes[1],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InputEvent {
    MouseMoveAbs {
        x_norm: u16,
        y_norm: u16,
    },
    MouseMoveRel {
        dx: i16,
        dy: i16,
    },
    MouseButton {
        button: u8, // 1=L, 2=R, 3=M, 4=X1, 5=X2
        down: bool,
    },
    MouseWheel {
        dx: i16,
        dy: i16,
    },
    KeyEvent {
        vk: u16,
        scancode: u16,
        down: bool,
        extended: bool,
    },
    GamepadState {
        buttons: u16,
        lt: u8,
        rt: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    },
    /// Non-clipboard direct UTF-8 text injection via Windows `KEYEVENTF_UNICODE`
    UnicodeText {
        text: String,
    },
    /// Synchronizes CapsLock / NumLock states cleanly
    LockStateSync {
        caps_lock: bool,
        num_lock: bool,
    },
    /// Native Windows Multi-Touch contact (`phase`: 0=down, 1=move, 2=up, 3=cancel)
    TouchContact {
        id: u32,
        phase: u8,
        x_norm: u16,
        y_norm: u16,
    },
    /// Native Windows Stylus / Apple Pencil contact (`phase`: 0=down, 1=move, 2=up, 3=cancel, 4=hover)
    /// `pressure`: 0..=1024; `tilt_x`/`tilt_y`: -90..=90 deg; `buttons`: bit0=barrel, bit1=eraser
    PenContact {
        phase: u8,
        x_norm: u16,
        y_norm: u16,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
    },
}

impl InputEvent {
    /// Returns true if this event releases an active held button, key, touch, pen, or neutralizes gamepad.
    pub fn is_release(&self) -> bool {
        match self {
            Self::MouseButton { down: false, .. }
            | Self::KeyEvent { down: false, .. }
            | Self::GamepadState {
                buttons: 0,
                lt: 0,
                rt: 0,
                lx: 0,
                ly: 0,
                rx: 0,
                ry: 0,
            } => true,
            Self::TouchContact { phase, .. } | Self::PenContact { phase, .. } => {
                *phase == 2 || *phase == 3
            }
            _ => false,
        }
    }
}

pub fn encode_input_batch(events: &[InputEvent]) -> Vec<u8> {
    let count = events.len().min(255);
    let mut out = Vec::with_capacity(1 + count * 10);
    out.push(count as u8);
    for ev in &events[..count] {
        match ev {
            InputEvent::MouseMoveAbs { x_norm, y_norm } => {
                out.push(1);
                out.extend_from_slice(&x_norm.to_le_bytes());
                out.extend_from_slice(&y_norm.to_le_bytes());
            }
            InputEvent::MouseMoveRel { dx, dy } => {
                out.push(2);
                out.extend_from_slice(&dx.to_le_bytes());
                out.extend_from_slice(&dy.to_le_bytes());
            }
            InputEvent::MouseButton { button, down } => {
                out.push(3);
                out.push(*button);
                out.push(*down as u8);
            }
            InputEvent::MouseWheel { dx, dy } => {
                out.push(4);
                out.extend_from_slice(&dx.to_le_bytes());
                out.extend_from_slice(&dy.to_le_bytes());
            }
            InputEvent::KeyEvent {
                vk,
                scancode,
                down,
                extended,
            } => {
                out.push(5);
                out.extend_from_slice(&vk.to_le_bytes());
                out.extend_from_slice(&scancode.to_le_bytes());
                out.push(*down as u8);
                out.push(*extended as u8);
            }
            InputEvent::GamepadState {
                buttons,
                lt,
                rt,
                lx,
                ly,
                rx,
                ry,
            } => {
                out.push(6);
                out.extend_from_slice(&buttons.to_le_bytes());
                out.push(*lt);
                out.push(*rt);
                out.extend_from_slice(&lx.to_le_bytes());
                out.extend_from_slice(&ly.to_le_bytes());
                out.extend_from_slice(&rx.to_le_bytes());
                out.extend_from_slice(&ry.to_le_bytes());
            }
            InputEvent::UnicodeText { text } => {
                let raw = text.as_bytes();
                let len = raw.len().min(512) as u16;
                out.push(7);
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&raw[..len as usize]);
            }
            InputEvent::LockStateSync {
                caps_lock,
                num_lock,
            } => {
                out.push(8);
                let flags = (*caps_lock as u8) | ((*num_lock as u8) << 1);
                out.push(flags);
            }
            InputEvent::TouchContact {
                id,
                phase,
                x_norm,
                y_norm,
            } => {
                out.push(9);
                out.extend_from_slice(&id.to_le_bytes());
                out.push(*phase);
                out.extend_from_slice(&x_norm.to_le_bytes());
                out.extend_from_slice(&y_norm.to_le_bytes());
            }
            InputEvent::PenContact {
                phase,
                x_norm,
                y_norm,
                pressure,
                tilt_x,
                tilt_y,
                buttons,
            } => {
                out.push(10);
                out.push(*phase);
                out.extend_from_slice(&x_norm.to_le_bytes());
                out.extend_from_slice(&y_norm.to_le_bytes());
                out.extend_from_slice(&pressure.to_le_bytes());
                out.push(*tilt_x as u8);
                out.push(*tilt_y as u8);
                out.push(*buttons);
            }
        }
    }
    out
}

pub fn decode_input_batch(bytes: &[u8]) -> Result<Vec<InputEvent>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let count = bytes[0] as usize;
    let mut pos = 1usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if pos >= bytes.len() {
            return Err(anyhow!("truncated input event batch"));
        }
        let kind = bytes[pos];
        pos += 1;
        match kind {
            1 => {
                if pos + 4 > bytes.len() { return Err(anyhow!("truncated MouseMoveAbs")); }
                let x_norm = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
                let y_norm = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
                pos += 4;
                out.push(InputEvent::MouseMoveAbs { x_norm, y_norm });
            }
            2 => {
                if pos + 4 > bytes.len() { return Err(anyhow!("truncated MouseMoveRel")); }
                let dx = i16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
                let dy = i16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
                pos += 4;
                out.push(InputEvent::MouseMoveRel { dx, dy });
            }
            3 => {
                if pos + 2 > bytes.len() { return Err(anyhow!("truncated MouseButton")); }
                let button = bytes[pos];
                let down = bytes[pos + 1] != 0;
                pos += 2;
                out.push(InputEvent::MouseButton { button, down });
            }
            4 => {
                if pos + 4 > bytes.len() { return Err(anyhow!("truncated MouseWheel")); }
                let dx = i16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
                let dy = i16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
                pos += 4;
                out.push(InputEvent::MouseWheel { dx, dy });
            }
            5 => {
                if pos + 6 > bytes.len() { return Err(anyhow!("truncated KeyEvent")); }
                let vk = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
                let scancode = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
                let down = bytes[pos + 4] != 0;
                let extended = bytes[pos + 5] != 0;
                pos += 6;
                out.push(InputEvent::KeyEvent { vk, scancode, down, extended });
            }
            6 => {
                if pos + 12 > bytes.len() { return Err(anyhow!("truncated GamepadState")); }
                let buttons = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
                let lt = bytes[pos + 2];
                let rt = bytes[pos + 3];
                let lx = i16::from_le_bytes(bytes[pos + 4..pos + 6].try_into().unwrap());
                let ly = i16::from_le_bytes(bytes[pos + 6..pos + 8].try_into().unwrap());
                let rx = i16::from_le_bytes(bytes[pos + 8..pos + 10].try_into().unwrap());
                let ry = i16::from_le_bytes(bytes[pos + 10..pos + 12].try_into().unwrap());
                pos += 12;
                out.push(InputEvent::GamepadState { buttons, lt, rt, lx, ly, rx, ry });
            }
            7 => {
                if pos + 2 > bytes.len() { return Err(anyhow!("truncated UnicodeText len")); }
                let len = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap()) as usize;
                pos += 2;
                if pos + len > bytes.len() { return Err(anyhow!("truncated UnicodeText body")); }
                let text = String::from_utf8(bytes[pos..pos + len].to_vec())
                    .map_err(|e| anyhow!("invalid UTF-8 UnicodeText: {e}"))?;
                pos += len;
                out.push(InputEvent::UnicodeText { text });
            }
            8 => {
                if pos + 1 > bytes.len() { return Err(anyhow!("truncated LockStateSync")); }
                let flags = bytes[pos];
                pos += 1;
                out.push(InputEvent::LockStateSync {
                    caps_lock: (flags & 0x01) != 0,
                    num_lock: (flags & 0x02) != 0,
                });
            }
            9 => {
                if pos + 9 > bytes.len() { return Err(anyhow!("truncated TouchContact")); }
                let id = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
                let phase = bytes[pos + 4];
                let x_norm = u16::from_le_bytes(bytes[pos + 5..pos + 7].try_into().unwrap());
                let y_norm = u16::from_le_bytes(bytes[pos + 7..pos + 9].try_into().unwrap());
                pos += 9;
                out.push(InputEvent::TouchContact { id, phase, x_norm, y_norm });
            }
            10 => {
                if pos + 10 > bytes.len() { return Err(anyhow!("truncated PenContact")); }
                let phase = bytes[pos];
                let x_norm = u16::from_le_bytes(bytes[pos + 1..pos + 3].try_into().unwrap());
                let y_norm = u16::from_le_bytes(bytes[pos + 3..pos + 5].try_into().unwrap());
                let pressure = u16::from_le_bytes(bytes[pos + 5..pos + 7].try_into().unwrap());
                let tilt_x = bytes[pos + 7] as i8;
                let tilt_y = bytes[pos + 8] as i8;
                let buttons = bytes[pos + 9];
                pos += 10;
                out.push(InputEvent::PenContact {
                    phase,
                    x_norm,
                    y_norm,
                    pressure,
                    tilt_x,
                    tilt_y,
                    buttons,
                });
            }
            other => return Err(anyhow!("unknown input event kind {other}")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{random_bytes, DIRECTION_S2C};
    use crate::fec::decode_missing_data;
    use crate::MAX_UDP_DATAGRAM;

    #[test]
    fn video_shards_stay_under_ipv6_safe_1200b_mtu() {
        let key = random_bytes::<32>();
        let cipher = SessionCipher::new(&key);
        let raw_frame: Vec<u8> = (0..18500).map(|i| ((i * 29 + 5) & 0xFF) as u8).collect();
        let shards = packetize_video_frame(
            7,
            123456,
            VideoCodecId::Hevc,
            true,
            VIDEO_FLAG_FULL_RANGE,
            &raw_frame,
            true,
            1.0,
        )
        .unwrap();
        let k = shards[0].data_shards as usize;
        let m = shards[0].parity_shards as usize;
        assert!(m >= 2);

        let mut received: Vec<Option<Vec<u8>>> = vec![None; k + m];
        for (idx, shard) in shards.iter().enumerate() {
            let wire = seal_udp_packet(
                &cipher,
                DIRECTION_S2C,
                99,
                UdpChannel::Video,
                idx as u64 + 1,
                &shard.encode(),
            )
            .unwrap();
            assert!(
                wire.len() <= MAX_UDP_DATAGRAM,
                "datagram {} exceeds 1200B IPv6 MTU!",
                wire.len()
            );
            if idx == 1 || idx == 5 {
                continue;
            }
            let (hdr, pt) = open_udp_packet(&cipher, DIRECTION_S2C, &wire).unwrap();
            assert_eq!(hdr.session_id, 99);
            let dec = VideoShard::decode(&pt).unwrap();
            received[dec.shard_index as usize] = Some(dec.data);
        }

        decode_missing_data(&mut received, k, m).unwrap();
        let mut rebuilt = Vec::new();
        for d in 0..k {
            rebuilt.extend_from_slice(received[d].as_ref().unwrap());
        }
        rebuilt.truncate(raw_frame.len());
        assert_eq!(rebuilt, raw_frame);
    }

    #[test]
    fn input_batch_with_unicode_and_locks_roundtrip() {
        let batch = vec![
            InputEvent::MouseMoveAbs { x_norm: 32768, y_norm: 16384 },
            InputEvent::MouseMoveRel { dx: -15, dy: 22 },
            InputEvent::MouseButton { button: 1, down: true },
            InputEvent::MouseWheel { dx: 0, dy: -120 },
            InputEvent::KeyEvent { vk: 0x41, scancode: 0x1E, down: true, extended: false },
            InputEvent::UnicodeText { text: "流光远程🚀OK".to_string() },
            InputEvent::LockStateSync { caps_lock: true, num_lock: false },
            InputEvent::TouchContact { id: 3, phase: 0, x_norm: 1000, y_norm: 2000 },
            InputEvent::PenContact {
                phase: 1,
                x_norm: 32768,
                y_norm: 49152,
                pressure: 768,
                tilt_x: -18,
                tilt_y: 24,
                buttons: 1,
            },
        ];
        let encoded = encode_input_batch(&batch);
        let decoded = decode_input_batch(&encoded).unwrap();
        assert_eq!(batch, decoded);
        assert!(InputEvent::PenContact { phase: 2, x_norm: 0, y_norm: 0, pressure: 0, tilt_x: 0, tilt_y: 0, buttons: 0 }.is_release());
        assert!(!InputEvent::PenContact { phase: 1, x_norm: 0, y_norm: 0, pressure: 512, tilt_x: 0, tilt_y: 0, buttons: 0 }.is_release());
    }
}
