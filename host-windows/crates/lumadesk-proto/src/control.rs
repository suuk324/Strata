use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMsgType {
    ClientHello = 0x01,
    ServerHello = 0x02,
    AuthRequest = 0x03,
    AuthResponse = 0x04,
    StartStream = 0x05,
    StreamStarted = 0x06,
    UpdateStreamConfig = 0x07,
    RequestKeyframe = 0x08,
    ClipboardSync = 0x09,
    StatsReport = 0x0A,
    Ping = 0x0B,
    Pong = 0x0C,
    LockScreen = 0x0D,
    Disconnect = 0x0E,
    ReliableInput = 0x0F,
    DisplayList = 0x10,
    ThumbnailRequest = 0x11,
    ThumbnailResponse = 0x12,
    PowerAction = 0x13,
    PrivacyModeUpdate = 0x14,
    AudioControlUpdate = 0x15,
    CursorShape = 0x16,
    SendCtrlAltDel = 0x17,
    HostNotice = 0x18,
    GameModeImeSwitch = 0x19,
    // V1.1 File Transfer & ConPTY Terminal messages (carried over ARQ Stream 1 & Stream 2)
    FileListReq = 0x20,
    FileListResp = 0x21,
    FileDownloadReq = 0x22,
    FileUploadInit = 0x23,
    FileChunk = 0x24,
    FileComplete = 0x25,
    TerminalOpen = 0x30,
    TerminalData = 0x31,
    TerminalResize = 0x32,
    TerminalClose = 0x33,
    ImageClipboardSync = 0x34,
    // V2.10 Quick Launch Applications (user-mode Start Menu / Desktop launcher)
    AppListReq = 0x35,
    AppListResp = 0x36,
    LaunchAppReq = 0x37,
    HostStateSync = 0x38,
    MicUplinkStatus = 0x39,
    MicUplinkStop = 0x3A,
    TerminalStatus = 0x3B,
    WindowListReq = 0x3C,
    WindowListResp = 0x3D,
    SelectCaptureWindow = 0x3E,
}

impl TryFrom<u8> for ControlMsgType {
    type Error = anyhow::Error;
    fn try_from(v: u8) -> Result<Self> {
        match v {
            0x01 => Ok(Self::ClientHello),
            0x02 => Ok(Self::ServerHello),
            0x03 => Ok(Self::AuthRequest),
            0x04 => Ok(Self::AuthResponse),
            0x05 => Ok(Self::StartStream),
            0x06 => Ok(Self::StreamStarted),
            0x07 => Ok(Self::UpdateStreamConfig),
            0x08 => Ok(Self::RequestKeyframe),
            0x09 => Ok(Self::ClipboardSync),
            0x0A => Ok(Self::StatsReport),
            0x0B => Ok(Self::Ping),
            0x0C => Ok(Self::Pong),
            0x0D => Ok(Self::LockScreen),
            0x0E => Ok(Self::Disconnect),
            0x0F => Ok(Self::ReliableInput),
            0x10 => Ok(Self::DisplayList),
            0x11 => Ok(Self::ThumbnailRequest),
            0x12 => Ok(Self::ThumbnailResponse),
            0x13 => Ok(Self::PowerAction),
            0x14 => Ok(Self::PrivacyModeUpdate),
            0x15 => Ok(Self::AudioControlUpdate),
            0x16 => Ok(Self::CursorShape),
            0x17 => Ok(Self::SendCtrlAltDel),
            0x18 => Ok(Self::HostNotice),
            0x19 => Ok(Self::GameModeImeSwitch),
            0x20 => Ok(Self::FileListReq),
            0x21 => Ok(Self::FileListResp),
            0x22 => Ok(Self::FileDownloadReq),
            0x23 => Ok(Self::FileUploadInit),
            0x24 => Ok(Self::FileChunk),
            0x25 => Ok(Self::FileComplete),
            0x30 => Ok(Self::TerminalOpen),
            0x31 => Ok(Self::TerminalData),
            0x32 => Ok(Self::TerminalResize),
            0x33 => Ok(Self::TerminalClose),
            0x34 => Ok(Self::ImageClipboardSync),
            0x35 => Ok(Self::AppListReq),
            0x36 => Ok(Self::AppListResp),
            0x37 => Ok(Self::LaunchAppReq),
            0x38 => Ok(Self::HostStateSync),
            0x39 => Ok(Self::MicUplinkStatus),
            0x3A => Ok(Self::MicUplinkStop),
            0x3B => Ok(Self::TerminalStatus),
            0x3C => Ok(Self::WindowListReq),
            0x3D => Ok(Self::WindowListResp),
            0x3E => Ok(Self::SelectCaptureWindow),
            _ => Err(anyhow!("unknown control message type: 0x{v:02x}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureWindowInfo {
    pub hwnd: u64,
    pub title: String,
    pub process_name: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowListResp {
    pub windows: Vec<CaptureWindowInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectCaptureWindow {
    pub hwnd: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub max_fps: u32,
    pub gpu_name: String,
    #[serde(default)]
    pub supports_nvenc_zero_copy: bool,
    #[serde(default)]
    pub supports_hdr10: bool,
    #[serde(default)]
    pub supports_yuv444: bool,
    #[serde(default)]
    pub supports_hardware_cursor: bool,
    #[serde(default)]
    pub supports_window_capture: bool,
    #[serde(default)]
    pub virtual_mic_ready: bool,
    #[serde(default)]
    pub virtual_mic_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol_version: u32,
    #[serde(default = "default_min_ver")]
    pub min_supported_version: u32,
    pub client_id: String,
    pub client_name: String,
    #[serde(default)]
    pub platform: String, // "ipad" | "iphone" | "windows"
    pub ephemeral_pubkey_b64: String,
    #[serde(default)]
    pub nonce_id: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_host_state_sync: bool,
}

fn default_min_ver() -> u32 {
    crate::MIN_SUPPORTED_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerHello {
    pub protocol_version: u32,
    #[serde(default = "default_min_ver")]
    pub min_supported_version: u32,
    pub compatible: bool,
    #[serde(default)]
    pub incompatible_reason: Option<String>,
    pub host_id: String,
    #[serde(default)]
    pub device_code: String,
    pub host_name: String,
    pub session_id: u32,
    pub ephemeral_pubkey_b64: String,
    pub salt_b64: String,
    /// Persistent Ed25519 host identity public key (32B base64) for TOFU pinning
    pub identity_pubkey_b64: String,
    /// Ed25519 signature over `"LD1" || client_eph || server_eph || salt` (64B base64)
    pub handshake_sig_b64: String,
    pub pairing_required: bool,
    pub capabilities: HostCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthRequest {
    pub pin: Option<String>,
    pub auth_token: Option<String>,
    #[serde(default)]
    pub client_ed25519_pub_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_uses_stream: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    pub ok: bool,
    pub auth_token: Option<String>,
    pub session_id: u32,
    pub displays: Vec<DisplayInfo>,
    #[serde(default)]
    pub error_code: Option<String>, // e.g. "ERR_RATE_LIMITED", "ERR_BAD_PIN", "ERR_DISABLED"
    #[serde(default)]
    pub retry_after_s: Option<u64>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_close_confirmation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mic_uplink_status: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_status: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicReceiverState {
    Receiving,
    Paused,
    Disabled,
    NoDevice,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicUplinkStatus {
    pub generation: u32,
    pub state: MicReceiverState,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicUplinkStop {
    pub generation: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartStreamRequest {
    pub display_index: u32,
    pub codec: String,       // "h264" | "hevc"
    pub width: u32,          // 0 = native
    pub height: u32,         // 0 = native
    pub fps: u32,            // 30 | 60 | 90 | 120 | 144
    pub bitrate_kbps: u32,
    pub audio_codec: String, // "pcm" | "opus" | "adpcm" | "none"
    #[serde(default = "default_true")]
    pub fec_enabled: bool,
    #[serde(default = "default_true")]
    pub full_range_sdr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr10: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yuv444: Option<bool>,
    #[serde(default = "default_true")]
    pub hardware_cursor: bool,
    /// The receiver cannot decode HDR or 4:4:4, even if enabled in host settings.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sdr_420_only: bool,
    #[serde(skip)]
    pub capture_hwnd: Option<u64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamStartedResponse {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: String,
    pub audio_codec: String,
    pub sample_rate: u32,
    pub channels: u8,
    #[serde(default)]
    pub encoder_name: String,
    #[serde(default)]
    pub full_range: bool,
    #[serde(default)]
    pub hdr10: bool,
    #[serde(default)]
    pub yuv444: bool,
    #[serde(default)]
    pub native_width: u32,
    #[serde(default)]
    pub native_height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_video_frame_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_hdr_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_hwnd: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStreamConfig {
    pub display_index: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub fps: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codec: Option<String>,
    pub hdr10: Option<bool>,
    pub yuv444: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardSync {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageClipboardSync {
    pub png_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsReport {
    pub rtt_ms: f32,
    pub loss_pct: f32,
    pub jitter_ms: f32,
    pub delay_gradient_ms: f32,
    pub decode_ms: f32,
    pub render_fps: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PingPong {
    pub client_ts_us: u64,
    pub server_ts_us: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorShapeMsg {
    pub shape_id: u32,
    pub width: u16,
    pub height: u16,
    pub hotspot_x: i16,
    pub hotspot_y: i16,
    /// Deflate-compressed RGBA32 bytes encoded as base64
    pub rgba_deflate_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostNoticeMsg {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStateSync {
    pub privacy_mode: String,
    pub host_mute_enabled: bool,
    pub audio_enabled: bool,
    pub allow_input_control: bool,
    pub mic_passthrough: bool,
    pub virtual_mic_ready: bool,
    pub virtual_mic_name: Option<String>,
    #[serde(default)]
    pub file_save_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryAnnouncement {
    pub host_id: String,
    #[serde(default)]
    pub device_code: String,
    pub host_name: String,
    pub media_port: u16,
    pub gpu_name: String,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub identity_fp: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingQrPayload {
    pub v: u32,
    pub host_id: String,
    #[serde(default)]
    pub device_code: String,
    pub name: String,
    pub ips: Vec<String>,
    pub port: u16,
    pub pin: String,
    #[serde(default)]
    pub identity_pub_b64: String,
    #[serde(default)]
    pub mac_addr: Option<String>,
    #[serde(default)]
    pub turn_relay: Option<String>,
    #[serde(default)]
    pub assist_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_worker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThumbnailResponse {
    pub jpeg_b64: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerActionMsg {
    pub action: String, // "lock" | "restart" | "shutdown"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyModeMsg {
    pub mode: String, // "off" | "black" | "wallpaper"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioControlMsg {
    pub stream_audio: Option<bool>,
    pub mute_host: Option<bool>,
}

// V1.1 File Transfer & ConPTY Terminal payloads
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntryInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileListReq {
    pub path: String, // "" = list Windows drives
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileListResp {
    pub path: String,
    pub entries: Vec<FileEntryInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDownloadReq {
    pub transfer_id: String,
    pub remote_path: String,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileUploadInit {
    pub transfer_id: String,
    pub file_name: String,
    pub target_dir: Option<String>,
    pub total_size: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChunkMsg {
    pub transfer_id: String,
    pub offset: u64,
    pub data_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileCompleteMsg {
    pub transfer_id: String,
    pub total_size: u64,
    pub sha256_hex: String,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalOpenMsg {
    pub term_id: u32,
    pub cols: u16,
    pub rows: u16,
    pub shell: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalDataMsg {
    pub term_id: u32,
    pub data_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalResizeMsg {
    pub term_id: u32,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatusKind {
    Ready,
    Rejected,
    Closed,
    Busy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalStatusMsg {
    pub term_id: u32,
    pub state: TerminalStatusKind,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickAppInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub icon_png_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppListResp {
    pub apps: Vec<QuickAppInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchAppReq {
    pub id: String,
    pub path: String,
}

pub fn encode_control_payload<T: Serialize>(msg_type: ControlMsgType, body: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(body)?;
    let mut out = Vec::with_capacity(1 + json.len());
    out.push(msg_type as u8);
    out.extend_from_slice(&json);
    Ok(out)
}

pub fn decode_control_payload(bytes: &[u8]) -> Result<(ControlMsgType, &[u8])> {
    if bytes.is_empty() {
        return Err(anyhow!("empty control payload"));
    }
    let msg_type = ControlMsgType::try_from(bytes[0])?;
    Ok((msg_type, &bytes[1..]))
}
