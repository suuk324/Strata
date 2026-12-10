use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lumadesk_audio::{opus_enc::LowLatencyOpusEncoder, AudioCapturer};
use lumadesk_capture::{
    enumerate_capture_windows, enumerate_displays, CaptureResult, ScreenCapturer,
};
use lumadesk_encode::{EncoderConfig, VideoEncoder};
use lumadesk_input::gamepad::{VirtualGamepadBridge, XUsbReport};
use lumadesk_input::{get_clipboard_text, lock_workstation, set_clipboard_text, InputInjector};
use lumadesk_net::privacy::{apply_privacy_mode, disable_privacy_curtain};
use lumadesk_net::server::{fit_stream_resolution, HostServer};
use lumadesk_proto::media::CursorPosPacket;
use lumadesk_proto::media::{InputEvent, VideoCodecId};
use serde_json::{json, Value};
use std::collections::VecDeque;
use strata_core::v5::{
    pacer::HighResFrameTimer,
    session::{
        CursorShape, RfiRequest, VideoFrame, VideoMetadata, FULL_RANGE, HDR10, KEYFRAME, YUV444,
    },
    signal::StreamProfile,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

pub struct CapturedVideo {
    pub frame: VideoFrame,
    pub recovery: Option<RfiRequest>,
    pub taken: AtomicBool,
}
use tokio::sync::mpsc;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub enum CaptureFrame {
    Cursor(CursorPosPacket, Option<CursorShape>),
    Haptics(u8, u8),
    Control(Value),
    Failed(String),
}

/// Monotonic 48kHz stereo sample clock (+480 per 10ms chunk) so `Session::send_opus`
/// always computes `offset == 480 > 0` and always attaches RFC 2198 RED redundancy.
pub(crate) fn next_audio_pts_48khz(sample_counter: &std::sync::atomic::AtomicU64) -> u32 {
    sample_counter.fetch_add(480, Ordering::Relaxed) as u32
}

pub enum CaptureCommand {
    Keyframe,
    Recovery(RfiRequest),
    Bitrate(u32),
    Format {
        full_range: bool,
        hdr10: bool,
        yuv444: bool,
        width: u32,
        height: u32,
        fps: Option<u32>,
        codec: Option<Codec>,
    },
    Privacy(String),
    HostApplyPrivacy(String),
    HostMute(bool),
    HostApplyHostMute(bool),
    Display(u32),
    Window(u64),
    Sources,
    Input(Vec<InputEvent>),
    Release,
    InputKeepalive,
    SetClipboard(String),
    GetClipboard,
    Lock,
}

pub struct CaptureWorker {
    pub frames: mpsc::Receiver<CaptureFrame>,
    pub audio: Option<mpsc::Receiver<(u32, Vec<u8>)>>,
    pub video: tokio::sync::watch::Receiver<Option<Arc<CapturedVideo>>>,
    commands: mpsc::Sender<CaptureCommand>,
    policy: tokio::sync::watch::Sender<lumadesk_net::HostSettings>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn start(server: Arc<HostServer>, profile: StreamProfile) -> Result<Self> {
        let (tx, frames) = mpsc::channel(128);
        let (audio_tx, audio) = mpsc::channel(256);
        let (video_tx, video) = tokio::sync::watch::channel(None);
        let (commands, rx) = mpsc::channel(128);
        let (policy, settings) = tokio::sync::watch::channel(server.store.settings());
        let stop = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_release = release.clone();
        let thread = std::thread::Builder::new()
            .name("strata-v5-capture".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let result = capture(
                    server,
                    profile,
                    &tx,
                    audio_tx,
                    video_tx,
                    settings,
                    rx,
                    worker_stop,
                    worker_release,
                );
                if let Err(error) = result {
                    let _ = tx.try_send(CaptureFrame::Failed(format!("{error:#}")));
                }
                if com.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })?;
        Ok(Self {
            frames,
            audio: Some(audio),
            video,
            commands,
            policy,
            stop,
            release,
            thread: Some(thread),
        })
    }

    pub fn update_policy(&self, settings: lumadesk_net::HostSettings) {
        self.policy.send_replace(settings);
    }

    pub fn command_sender(&self) -> mpsc::Sender<CaptureCommand> {
        self.commands.clone()
    }

    pub fn command(&self, command: CaptureCommand) {
        if matches!(command, CaptureCommand::Release) || self.commands.try_send(command).is_err() {
            self.release.store(true, Ordering::Release);
        }
    }

    pub fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.release.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ColorMode {
    full_range: bool,
    hdr10: bool,
    yuv444: bool,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NormalizedCaptureConfig {
    pub full_range: bool,
    pub hdr10: bool,
    pub yuv444: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: Codec,
}

pub(crate) fn normalize_capture_config(
    src_w: u32,
    src_h: u32,
    full_range: bool,
    hdr10: bool,
    yuv444: bool,
    req_w: u32,
    req_h: u32,
    fps: u32,
    codec: Codec,
) -> NormalizedCaptureConfig {
    let (width, height) = fit_stream_resolution(src_w, src_h, req_w, req_h).unwrap_or((req_w, req_h));
    NormalizedCaptureConfig {
        full_range,
        hdr10,
        yuv444: yuv444 && !hdr10,
        width,
        height,
        fps,
        codec,
    }
}

pub(crate) fn should_rebuild_capture_path(
    src_w: u32,
    src_h: u32,
    current_color: (bool, bool, bool, u32, u32),
    current_fps: u32,
    current_codec: Codec,
    next_color: (bool, bool, bool, u32, u32),
    next_fps: u32,
    next_codec: Codec,
) -> bool {
    let current = normalize_capture_config(
        src_w,
        src_h,
        current_color.0,
        current_color.1,
        current_color.2,
        current_color.3,
        current_color.4,
        current_fps,
        current_codec,
    );
    let next = normalize_capture_config(
        src_w,
        src_h,
        next_color.0,
        next_color.1,
        next_color.2,
        next_color.3,
        next_color.4,
        next_fps,
        next_codec,
    );
    current != next
}

#[derive(Default)]
struct PrivacyCurtain(bool);

impl Drop for PrivacyCurtain {
    fn drop(&mut self) {
        if self.0 {
            disable_privacy_curtain();
        }
    }
}

struct HostMute {
    active: bool,
    restore: fn() -> bool,
}

impl Default for HostMute {
    fn default() -> Self {
        Self {
            active: false,
            restore: lumadesk_audio::mute::restore_original_audio_endpoint,
        }
    }
}

impl HostMute {
    fn apply(&mut self, enable: impl FnOnce() -> Result<()>) -> Result<()> {
        match enable() {
            Ok(()) => {
                self.active = true;
                Ok(())
            }
            Err(error) => {
                (self.restore)();
                Err(error)
            }
        }
    }
}

impl Drop for HostMute {
    fn drop(&mut self) {
        if self.active {
            (self.restore)();
        }
    }
}

const DPB_SAFE_DEPTH: usize = 3;

fn recover_reference(
    request: RfiRequest,
    history: &VecDeque<(u32, u64)>,
    mut invalidate: impl FnMut(u64) -> bool,
) -> bool {
    let Some(id) = request.last_good_frame_id else {
        return false;
    };
    let Some(at) = history.iter().position(|(frame, _)| *frame == id) else {
        return false;
    };
    let missing_count = history.len() - 1 - at;
    if !(1..=DPB_SAFE_DEPTH).contains(&missing_count) {
        return false;
    }
    history
        .iter()
        .skip(at + 1)
        .all(|(_, timestamp)| invalidate(*timestamp))
}

struct CapturePath {
    encoder: VideoEncoder,
    source: ScreenCapturer,
    full_range: bool,
    codec: Codec,
    width: u32,
    height: u32,
}

impl CapturePath {
    fn new(
        display: u32,
        window: Option<u64>,
        codec: Codec,
        fps: u32,
        bitrate: u32,
        color: ColorMode,
        hardware_cursor: bool,
    ) -> Result<Self> {
        let create = |hdr10| match window {
            Some(hwnd) => ScreenCapturer::new_for_window(display, hwnd),
            None => ScreenCapturer::new_with_options(display, hdr10, hardware_cursor),
        };
        let encode = |source: &ScreenCapturer, codec: Codec, hdr10: bool, yuv444: bool| {
            let (width, height) = source.native_size();
            let (out_width, out_height) =
                fit_stream_resolution(width, height, color.width, color.height)?;
            let config = EncoderConfig {
                codec: if codec == Codec::H265 {
                    VideoCodecId::Hevc
                } else {
                    VideoCodecId::H264
                },
                src_width: width,
                src_height: height,
                out_width,
                out_height,
                fps,
                bitrate_kbps: bitrate,
                full_range: color.full_range && !hdr10,
                hdr10,
                yuv444,
            };
            let encoder = VideoEncoder::new(config, Some(&source.device), Some(&source.context))?;
            Ok::<_, anyhow::Error>((encoder, out_width, out_height))
        };
        if color.hdr10 && codec == Codec::H265 && window.is_none() {
            let hdr = (|| -> Result<Self> {
                let mut source = create(true)?;
                anyhow::ensure!(source.target.desktop_hdr_enabled != Some(false));
                anyhow::ensure!(
                    matches!(source.capture_frame(300)?, CaptureResult::Frame(_))
                        && source.has_fp16_frame()
                );
                let (mut encoder, width, height) = encode(&source, codec, true, false)?;
                anyhow::ensure!(encoder.is_hdr10);
                encoder
                    .validate_hdr_capture(&source.last_frame().context("missing HDR surface")?)?;
                Ok(Self {
                    source,
                    encoder,
                    full_range: false,
                    codec,
                    width,
                    height,
                })
            })();
            if let Ok(path) = hdr {
                return Ok(path);
            }
        }
        let source = create(false)?;
        let ((encoder, width, height), codec) = match encode(&source, codec, false, color.yuv444) {
            Ok(encoder) => (encoder, codec),
            Err(_) => match encode(&source, codec, false, false) {
                Ok(encoder) => (encoder, codec),
                Err(_) if codec == Codec::H265 => {
                    (encode(&source, Codec::H264, false, false)?, Codec::H264)
                }
                Err(error) => return Err(error),
            },
        };
        Ok(Self {
            source,
            encoder,
            full_range: color.full_range,
            codec,
            width,
            height,
        })
    }

    fn format_frames(&self, fps: u32, bitrate_kbps: u32, window_hwnd: Option<u64>) -> [CaptureFrame; 2] {
        let codec_name = if self.codec == Codec::H265 {
            "hevc"
        } else {
            "h264"
        };
        let window_hwnd_val = window_hwnd.map(|h| h.to_string());
        [
            CaptureFrame::Control(json!({
                "type": "format",
                "width": self.width,
                "height": self.height,
                "fps": fps,
                "codec": codec_name,
                "bitrate_kbps": bitrate_kbps,
                "full_range": self.full_range,
                "hdr10": self.encoder.is_hdr10,
                "yuv444": self.encoder.is_yuv444,
                "window_hwnd": window_hwnd_val,
            })),
            CaptureFrame::Control(json!({
                "type": "stream_started",
                "width": self.width,
                "height": self.height,
                "fps": fps,
                "codec": codec_name,
                "bitrate_kbps": bitrate_kbps,
                "audio_codec": "opus",
                "sample_rate": 48000,
                "channels": 2,
                "full_range": self.full_range,
                "hdr10": self.encoder.is_hdr10,
                "yuv444": self.encoder.is_yuv444,
                "window_hwnd": window_hwnd_val,
            })),
        ]
    }
}

struct CaptureAwake;

impl CaptureAwake {
    fn new() -> Self {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)
        };
        Self
    }
}

impl Drop for CaptureAwake {
    fn drop(&mut self) {
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

fn capture(
    server: Arc<HostServer>,
    profile: StreamProfile,
    tx: &mpsc::Sender<CaptureFrame>,
    audio_tx: mpsc::Sender<(u32, Vec<u8>)>,
    video: tokio::sync::watch::Sender<Option<Arc<CapturedVideo>>>,
    mut policy: tokio::sync::watch::Receiver<lumadesk_net::HostSettings>,
    mut commands: mpsc::Receiver<CaptureCommand>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
) -> Result<()> {
    let _awake = CaptureAwake::new();
    let mut codec = if profile.codec == "hevc" {
        Codec::H265
    } else {
        Codec::H264
    };
    let mut settings = policy.borrow_and_update().clone();
    let displays = enumerate_displays()?;
    let mut display = displays
        .iter()
        .find(|item| item.info.primary)
        .or(displays.first())
        .context("未找到可捕获的显示器")?
        .info
        .index;
    let mut fps = u32::from(profile.fps).clamp(15, settings.max_fps.clamp(15, 120));
    let mut bitrate = profile.bitrate_kbps.clamp(500, 50_000);
    let mut color = ColorMode {
        full_range: profile.full_range_sdr,
        hdr10: profile.hdr,
        yuv444: profile.true_color_444 && !profile.hdr,
        width: u32::from(profile.width),
        height: u32::from(profile.height),
    };
    let hardware_cursor = profile.hardware_cursor;
    let mut path = Some(CapturePath::new(
        display,
        None,
        codec,
        fps,
        bitrate,
        color,
        hardware_cursor,
    )?);
    let mut format_changed = true;
    let mut privacy = PrivacyCurtain::default();
    if settings.privacy_mode != "off" {
        apply_privacy_mode(&settings.privacy_mode);
        privacy.0 = true;
    }
    let mut host_mute = HostMute::default();
    if settings.host_mute_enabled {
        if let Err(error) = host_mute.apply(|| lumadesk_audio::mute::enable_host_mute().map(|_| ()))
        {
            server.report_host_mute_failure(error.to_string());
        }
    }
    let mut injector = InputInjector::new(path.as_ref().unwrap().source.target.rect);
    let mut window = None;
    let mut keyframe = true;
    let started = Instant::now();
    let mut audio = None;
    let audio_pts_samples = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut timer = HighResFrameTimer::new(fps)?;
    let cursor_sampler = CursorSampler::start(tx.clone())?;
    let mut frame_id = 0u32;
    let mut history = VecDeque::<(u32, u64)>::new();
    let mut recovery = None;
    let mut last_frame = Instant::now();
    let mut last_input = Instant::now();
    let mut last_pad_input = last_input;
    let mut gamepad: Option<VirtualGamepadBridge> = None;
    let mut gamepad_retry = last_input;
    let mut last_dxgi_cursor_active = false;
    let mut next_dxgi_probe = Instant::now() + Duration::from_secs(3);
    while !stop.load(Ordering::Acquire) {
        timer.wait_next();
        if policy.has_changed().unwrap_or(false) {
            settings = policy.borrow_and_update().clone();
        }
        if !settings.allow_remote_control {
            break;
        }
        let release_pending = release.swap(false, Ordering::AcqRel);
        if release_pending
            || !settings.allow_input_control
            || last_input.elapsed() > Duration::from_secs(3)
        {
            injector.release_all();
            if let Some(bridge) = gamepad.take() {
                if bridge.is_rumbling() {
                    let _ = tx.try_send(CaptureFrame::Haptics(0, 0));
                }
            }
        }
        if last_pad_input.elapsed() > Duration::from_millis(750) {
            if let Some(bridge) = gamepad.take() {
                if bridge.is_rumbling() {
                    let _ = tx.try_send(CaptureFrame::Haptics(0, 0));
                }
            }
        }
        if profile.audio_enabled && settings.audio_enabled && audio.is_none() {
            let mut opus = LowLatencyOpusEncoder::new(128_000)?;
            let audio_tx_c = audio_tx.clone();
            let pts_counter = audio_pts_samples.clone();
            audio = Some(AudioCapturer::start(move |pcm| {
                if let Ok(bytes) = opus.encode_10ms_stereo(pcm) {
                    let cur = next_audio_pts_48khz(&pts_counter);
                    let _ = audio_tx_c.try_send((cur, bytes));
                }
            })?);
        } else if !settings.audio_enabled {
            audio.take();
        }
        while let Ok(command) = commands.try_recv() {
            if release_pending && matches!(&command, CaptureCommand::Input(_)) {
                continue;
            }
            match command {
                CaptureCommand::Keyframe => keyframe = true,
                CaptureCommand::Recovery(request) => {
                    let recovered = recover_reference(request, &history, |lost| {
                        path.as_mut()
                            .is_some_and(|path| path.encoder.invalidate_ref_frame(lost))
                    });
                    if recovered {
                        recovery = Some(request);
                    } else {
                        recovery = None;
                        keyframe = true;
                    }
                }
                CaptureCommand::Bitrate(kbps) if bitrate != kbps => {
                    bitrate = kbps;
                    if let Some(p) = path.as_mut() {
                        p.encoder.set_bitrate_kbps(kbps);
                    }
                }
                CaptureCommand::Format {
                    full_range,
                    hdr10,
                    yuv444,
                    width,
                    height,
                    fps: requested_fps,
                    codec: requested_codec,
                } => {
                    let next_codec = requested_codec.unwrap_or(codec);
                    let next_fps = requested_fps
                        .unwrap_or(fps)
                        .clamp(15, settings.max_fps.clamp(15, 120));
                    let next_color = ColorMode {
                        full_range,
                        hdr10,
                        yuv444: yuv444 && !hdr10,
                        width,
                        height,
                    };
                    let (src_w, src_h) = path
                        .as_ref()
                        .map(|p| p.source.native_size())
                        .unwrap_or((color.width, color.height));
                    let rebuild = path.is_none()
                        || should_rebuild_capture_path(
                            src_w,
                            src_h,
                            (
                                color.full_range,
                                color.hdr10,
                                color.yuv444,
                                color.width,
                                color.height,
                            ),
                            fps,
                            codec,
                            (
                                next_color.full_range,
                                next_color.hdr10,
                                next_color.yuv444,
                                next_color.width,
                                next_color.height,
                            ),
                            next_fps,
                            next_codec,
                        );
                    color = next_color;
                    if rebuild {
                        // Drop existing DXGI OutputDuplication before re-creating so Windows
                        // never rejects DuplicateOutput and forces a fallback to slower WGC.
                        drop(path.take());
                        history.clear();
                        recovery = None;
                        match CapturePath::new(
                            display,
                            window,
                            next_codec,
                            next_fps,
                            bitrate,
                            next_color,
                            hardware_cursor,
                        ) {
                            Ok(next) => {
                                path = Some(next);
                                color = next_color;
                                codec = next_codec;
                                fps = next_fps;
                                timer = HighResFrameTimer::new(fps)?;
                                format_changed = true;
                                keyframe = true;
                            }
                            Err(_) => {
                                path = Some(CapturePath::new(
                                    display,
                                    window,
                                    codec,
                                    fps,
                                    bitrate,
                                    color,
                                    hardware_cursor,
                                )?);
                            }
                        }
                    }
                }
                CaptureCommand::Privacy(mode) if settings.allow_input_control => {
                    apply_privacy_mode(&mode);
                    privacy.0 = mode != "off";
                    let mut st = server.store.settings();
                    if st.privacy_mode != mode {
                        st.privacy_mode = mode.clone();
                        server.store.update_settings(st);
                        server.notify_host_state_changed();
                    }
                    let _ =
                        tx.try_send(CaptureFrame::Control(json!({"type":"privacy","mode":mode})));
                }
                CaptureCommand::HostApplyPrivacy(mode) => {
                    apply_privacy_mode(&mode);
                    privacy.0 = mode != "off";
                    let _ =
                        tx.try_send(CaptureFrame::Control(json!({"type":"privacy","mode":mode})));
                }
                CaptureCommand::HostMute(mute) if settings.allow_input_control => {
                    if mute && !host_mute.active {
                        match lumadesk_audio::mute::enable_host_mute() {
                            Ok(_) => host_mute.active = true,
                            Err(error) => {
                                lumadesk_audio::mute::restore_original_audio_endpoint();
                                let _ = tx.try_send(CaptureFrame::Control(
                                    json!({"type":"notice","message":error.to_string()}),
                                ));
                            }
                        }
                    } else if !mute && host_mute.active {
                        lumadesk_audio::mute::restore_original_audio_endpoint();
                        host_mute.active = false;
                    }
                    let mut st = server.store.settings();
                    if st.host_mute_enabled != host_mute.active {
                        st.host_mute_enabled = host_mute.active;
                        server.store.update_settings(st);
                        server.notify_host_state_changed();
                    }
                    let _ = tx.try_send(CaptureFrame::Control(
                        json!({"type":"host_mute","muted":host_mute.active}),
                    ));
                }
                CaptureCommand::HostApplyHostMute(mute) => {
                    if mute && !host_mute.active {
                        match lumadesk_audio::mute::enable_host_mute() {
                            Ok(_) => host_mute.active = true,
                            Err(error) => {
                                lumadesk_audio::mute::restore_original_audio_endpoint();
                                server.report_host_mute_failure(error.to_string());
                                let _ = tx.try_send(CaptureFrame::Control(
                                    json!({"type":"notice","message":error.to_string()}),
                                ));
                            }
                        }
                    } else if !mute && host_mute.active {
                        lumadesk_audio::mute::restore_original_audio_endpoint();
                        host_mute.active = false;
                    }
                    let _ = tx.try_send(CaptureFrame::Control(
                        json!({"type":"host_mute","muted":host_mute.active}),
                    ));
                }
                CaptureCommand::Display(index) => {
                    drop(path.take());
                    history.clear();
                    recovery = None;
                    match CapturePath::new(index, None, codec, fps, bitrate, color, hardware_cursor)
                    {
                        Ok(next) => {
                            injector.release_all();
                            injector.set_display_rect(next.source.target.rect);
                            display = index;
                            window = None;
                            path = Some(next);
                            format_changed = true;
                            keyframe = true;
                        }
                        Err(_) => {
                            path = Some(CapturePath::new(
                                display,
                                window,
                                codec,
                                fps,
                                bitrate,
                                color,
                                hardware_cursor,
                            )?);
                        }
                    }
                }
                CaptureCommand::Window(hwnd) if hwnd == 0 => {
                    drop(path.take());
                    history.clear();
                    recovery = None;
                    match CapturePath::new(
                        display,
                        None,
                        codec,
                        fps,
                        bitrate,
                        color,
                        hardware_cursor,
                    ) {
                        Ok(next) => {
                            injector.release_all();
                            injector.set_display_rect(next.source.target.rect);
                            window = None;
                            path = Some(next);
                            format_changed = true;
                            keyframe = true;
                        }
                        Err(_) => {
                            path = Some(CapturePath::new(
                                display,
                                window,
                                codec,
                                fps,
                                bitrate,
                                color,
                                hardware_cursor,
                            )?);
                        }
                    }
                }
                CaptureCommand::Window(0) => {
                    drop(path.take());
                    history.clear();
                    recovery = None;
                    match CapturePath::new(display, None, codec, fps, bitrate, color, hardware_cursor) {
                        Ok(next) => {
                            injector.release_all();
                            injector.set_display_rect(next.source.target.rect);
                            window = None;
                            path = Some(next);
                            format_changed = true;
                            keyframe = true;
                        }
                        Err(_) => {
                            path = Some(CapturePath::new(
                                display, window, codec, fps, bitrate, color, hardware_cursor,
                            )?);
                        }
                    }
                }
                CaptureCommand::Window(hwnd) => {
                    drop(path.take());
                    history.clear();
                    recovery = None;
                    match CapturePath::new(
                        display,
                        Some(hwnd),
                        codec,
                        fps,
                        bitrate,
                        color,
                        hardware_cursor,
                    ) {
                        Ok(next) => {
                            if let Some(rect) = next.source.current_window_rect(hwnd) {
                                injector.release_all();
                                injector.set_display_rect(rect);
                                window = Some(hwnd);
                                path = Some(next);
                                format_changed = true;
                                keyframe = true;
                            } else {
                                path = Some(CapturePath::new(
                                    display,
                                    window,
                                    codec,
                                    fps,
                                    bitrate,
                                    color,
                                    hardware_cursor,
                                )?);
                            }
                        }
                        Err(_) => {
                            path = Some(CapturePath::new(
                                display,
                                window,
                                codec,
                                fps,
                                bitrate,
                                color,
                                hardware_cursor,
                            )?);
                        }
                    }
                }
                CaptureCommand::Sources => {
                    let displays: Vec<_> = enumerate_displays()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|item| item.info)
                        .collect();
                    let windows: Vec<_> = enumerate_capture_windows()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|item| serialize_capture_window_json(&item))
                        .collect();
                    let _ = tx.try_send(CaptureFrame::Control(
                        json!({"type":"sources","displays":displays,"windows":windows}),
                    ));
                }
                CaptureCommand::Input(events) if settings.allow_input_control => {
                    let window_rect = window.map(|hwnd| path.as_ref().unwrap().source.current_window_rect(hwnd));
                    let (events, resolved_rect) = filter_input_for_window(events, window_rect);
                    if let Some(rect) = resolved_rect {
                        injector.set_display_rect(rect);
                    }
                    if events.is_empty() {
                        continue;
                    }
                    let mut input_start = 0;
                    for (index, event) in events.iter().enumerate() {
                        if let InputEvent::GamepadState {
                            buttons,
                            lt,
                            rt,
                            lx,
                            ly,
                            rx,
                            ry,
                        } = *event
                        {
                            injector.apply_events(&events[input_start..index]);
                            input_start = index + 1;
                            if gamepad.is_none()
                                && Instant::now() >= gamepad_retry
                                && !event.is_release()
                            {
                                gamepad = VirtualGamepadBridge::connect().ok();
                                gamepad_retry = Instant::now() + Duration::from_secs(3);
                            }
                            if let Some(bridge) = &mut gamepad {
                                let _ = bridge.submit_state(XUsbReport {
                                    buttons,
                                    left_trigger: lt,
                                    right_trigger: rt,
                                    thumb_lx: lx,
                                    thumb_ly: ly,
                                    thumb_rx: rx,
                                    thumb_ry: ry,
                                });
                                last_pad_input = Instant::now();
                            }
                        }
                    }
                    injector.apply_events(&events[input_start..]);
                    last_input = Instant::now();
                }
                CaptureCommand::Release => {
                    injector.release_all();
                    if let Some(bridge) = gamepad.take() {
                        if bridge.is_rumbling() {
                            let _ = tx.try_send(CaptureFrame::Haptics(0, 0));
                        }
                    }
                }
                CaptureCommand::InputKeepalive if settings.allow_input_control => {
                    last_input = Instant::now()
                }
                CaptureCommand::SetClipboard(text) if settings.allow_clipboard => {
                    let _ = set_clipboard_text(&text);
                }
                CaptureCommand::GetClipboard if settings.allow_clipboard => {
                    if let Some(text) = get_clipboard_text().filter(|s| s.len() <= 131_072) {
                        let _ = tx.try_send(CaptureFrame::Control(
                            json!({"type":"clipboard","text":text}),
                        ));
                    }
                }
                CaptureCommand::Lock if settings.allow_input_control => {
                    let _ = lock_workstation();
                }
                _ => {}
            }
        }

        if let Some(bridge) = &mut gamepad {
            if let Some(haptics) = bridge.poll_haptics() {
                let _ = tx.try_send(CaptureFrame::Haptics(
                    haptics.left_motor,
                    haptics.right_motor,
                ));
            }
        }

        // Periodically probe DXGI Desktop Duplication recovery after Lock Screen / UAC fallback.
        if window.is_none()
            && !path.as_ref().unwrap().source.is_using_dxgi()
            && Instant::now() >= next_dxgi_probe
        {
            next_dxgi_probe = Instant::now() + Duration::from_secs(3);
            let prev_size = path.as_ref().unwrap().source.native_size();
            if path.as_mut().unwrap().source.try_recover_dxgi(color.hdr10) {
                let next_rect = path.as_ref().unwrap().source.target.rect;
                injector.set_display_rect(next_rect);
                if path.as_ref().unwrap().source.native_size() != prev_size {
                    drop(path.take());
                    history.clear();
                    recovery = None;
                    path = Some(CapturePath::new(
                        display, None, codec, fps, bitrate, color, hardware_cursor,
                    )?);
                    format_changed = true;
                }
                keyframe = true;
            }
        }

        let texture = match path.as_mut().unwrap().source.capture_frame(0)? {
            CaptureResult::Frame(texture) => Some(texture),
            CaptureResult::Timeout
                if keyframe || last_frame.elapsed() >= Duration::from_millis(500) =>
            {
                path.as_ref().unwrap().source.last_frame()
            }
            CaptureResult::Timeout => None,
            CaptureResult::DeviceLost => {
                drop(path.take());
                history.clear();
                recovery = None;
                let next = match CapturePath::new(
                    display, window, codec, fps, bitrate, color, hardware_cursor,
                ) {
                    Ok(next) => next,
                    Err(error) if window.is_some() => {
                        tracing::warn!("Window capture unavailable, restoring desktop capture: {error:#}");
                        window = None;
                        injector.release_all();
                        CapturePath::new(display, None, codec, fps, bitrate, color, hardware_cursor)?
                    }
                    Err(error) => return Err(error),
                };
                injector.set_display_rect(next.source.target.rect);
                path = Some(next);
                format_changed = true;
                keyframe = true;
                None
            }
        };
        let source = &mut path.as_mut().unwrap().source;
        if source.backend_name == "DXGI" {
            last_dxgi_cursor_active = true;
            if let Some(cursor) = source.take_cursor_update() {
                cursor_sampler
                    .target
                    .lock()
                    .unwrap()
                    .replace((source.target.rect, cursor.shape_id));
                if let Some(shape) = cursor.shape_changed {
                    let shape = CursorShape {
                        id: shape.shape_id,
                        width: shape.width,
                        height: shape.height,
                        hotspot_x: shape.hotspot_x,
                        hotspot_y: shape.hotspot_y,
                        rgba_deflate: lumadesk_net::pacer::compress_raw_deflate(&shape.rgba32),
                    };
                    let position = CursorPosPacket {
                        cursor_seq: cursor_sampler.sequence.fetch_add(1, Ordering::Relaxed),
                        shape_id: if cursor.visible { cursor.shape_id } else { 0 },
                        x_norm: cursor.x_norm,
                        y_norm: cursor.y_norm,
                    };
                    let _ = tx.try_send(CaptureFrame::Cursor(position, Some(shape)));
                }
            }
        } else {
            cursor_sampler.target.lock().unwrap().take();
            if last_dxgi_cursor_active {
                last_dxgi_cursor_active = false;
                let hide = CursorPosPacket {
                    cursor_seq: cursor_sampler.sequence.fetch_add(1, Ordering::Relaxed),
                    shape_id: 0,
                    x_norm: 0,
                    y_norm: 0,
                };
                let _ = tx.try_send(CaptureFrame::Cursor(hide, None));
            }
        }
        if format_changed {
            let [f0, f1] = path.as_ref().unwrap().format_frames(fps, bitrate, window);
            if tx.try_send(f0).is_err() {
                continue;
            }
            let _ = tx.try_send(f1);
            format_changed = false;
        }
        if let Some(texture) = texture {
            let p = path.as_mut().unwrap();
            if keyframe {
                p.encoder.force_keyframe();
            }
            keyframe = false;
            let timestamp = started.elapsed().as_micros() as u64;
            for frame in p
                .encoder
                .encode_d3d11_texture(&p.source.context, &texture, timestamp)?
            {
                frame_id = frame_id.wrapping_add(1);
                history.push_back((frame_id, frame.timestamp_us));
                if history.len() > 240 {
                    history.pop_front();
                }
                let mut flags = 0;
                if frame.is_keyframe {
                    flags |= KEYFRAME;
                }
                if p.full_range {
                    flags |= FULL_RANGE;
                }
                if p.encoder.is_hdr10 {
                    flags |= HDR10;
                }
                if p.encoder.is_yuv444 {
                    flags |= YUV444;
                }
                let mut candidate = Some(VideoFrame {
                    metadata: VideoMetadata {
                        frame_id,
                        pts_us: frame.timestamp_us,
                        width: p.width as u16,
                        height: p.height as u16,
                        codec: if p.codec == Codec::H265 {
                            VideoCodecId::Hevc
                        } else {
                            VideoCodecId::H264
                        },
                        flags,
                    },
                    bytes: frame.data,
                });
                let is_key = (flags & KEYFRAME) != 0;
                video.send_if_modified(|current| {
                    if let Some(prev) = current.as_ref() {
                        if (prev.frame.metadata.flags & KEYFRAME) != 0
                            && !is_key
                            && !prev.taken.load(Ordering::Acquire)
                        {
                            return false;
                        }
                    }
                    let frame = candidate.take().expect("captured video candidate");
                    *current = Some(Arc::new(CapturedVideo {
                        frame,
                        recovery: recovery.take(),
                        taken: AtomicBool::new(false),
                    }));
                    true
                });
            }
            last_frame = Instant::now();
        }
    }
    injector.release_all();
    Ok(())
}

type CursorTarget = (windows::Win32::Foundation::RECT, u32);

struct CursorSampler {
    target: Arc<Mutex<Option<CursorTarget>>>,
    sequence: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CursorSampler {
    fn start(tx: mpsc::Sender<CaptureFrame>) -> Result<Self> {
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};
        let timer = HighResFrameTimer::new(240)?;
        let target = Arc::new(Mutex::new(None::<CursorTarget>));
        let sequence = Arc::new(AtomicU32::new(1));
        let stop = Arc::new(AtomicBool::new(false));
        let (worker_target, worker_seq, worker_stop) =
            (target.clone(), sequence.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("strata-v5-cursor".into())
            .spawn(move || {
                let mut timer = timer;
                let mut previous = None;
                while !worker_stop.load(Ordering::Acquire) {
                    timer.wait_next();
                    let state = *worker_target.lock().unwrap();
                    let next = state.and_then(|(rect, shape_id)| {
                        let mut info = CURSORINFO {
                            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                            ..Default::default()
                        };
                        unsafe { GetCursorInfo(&mut info) }.ok()?;
                        let (x, y) = (info.ptScreenPos.x, info.ptScreenPos.y);
                        if (info.flags.0 & CURSOR_SHOWING.0) == 0
                            || x < rect.left
                            || y < rect.top
                            || x >= rect.right
                            || y >= rect.bottom
                        {
                            return None;
                        }
                        let norm = |value: i32, edge: i32, limit: i32| {
                            (((value - edge) as f64 / f64::from((limit - edge).max(1)))
                                * f64::from(u16::MAX)) as u16
                        };
                        Some((
                            shape_id,
                            norm(x, rect.left, rect.right),
                            norm(y, rect.top, rect.bottom),
                        ))
                    });
                    if next != previous {
                        let (shape_id, x_norm, y_norm) = next.unwrap_or_default();
                        let cursor = CursorPosPacket {
                            cursor_seq: worker_seq.fetch_add(1, Ordering::Relaxed),
                            shape_id,
                            x_norm,
                            y_norm,
                        };
                        if tx.try_send(CaptureFrame::Cursor(cursor, None)).is_ok() {
                            previous = next;
                        }
                    }
                }
            })?;
        Ok(Self {
            target,
            sequence,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for CursorSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serialize_capture_window_json(item: &lumadesk_proto::control::CaptureWindowInfo) -> Value {
    json!({
        "hwnd": item.hwnd.to_string(),
        "title": item.title,
        "process_name": item.process_name,
        "width": item.width,
        "height": item.height,
    })
}

fn filter_input_for_window(
    events: Vec<InputEvent>,
    window_rect: Option<Option<windows::Win32::Foundation::RECT>>,
) -> (Vec<InputEvent>, Option<windows::Win32::Foundation::RECT>) {
    match window_rect {
        None => (events, None),
        Some(Some(rect)) => (events, Some(rect)),
        Some(None) => (events.into_iter().filter(|e| e.is_release()).collect(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn rfi_invalidates_all_dirty_frames_within_dpb_depth_and_forces_idr_beyond() {
        // missing_count = 2 (within 1..=3): must invalidate both 120 and 130 in order.
        let history = VecDeque::from([(19, 110), (20, 120), (21, 130)]);
        let mut invalidated = Vec::new();
        assert!(recover_reference(
            RfiRequest {
                last_good_frame_id: Some(19)
            },
            &history,
            |lost| {
                invalidated.push(lost);
                true
            }
        ));
        assert_eq!(invalidated, vec![120, 130]);

        // missing_count = 3 (boundary of 4-frame DPB): invalidates all 3 dirty frames.
        let history3 = VecDeque::from([(19, 110), (20, 120), (21, 130), (22, 140)]);
        let mut invalidated3 = Vec::new();
        assert!(recover_reference(
            RfiRequest {
                last_good_frame_id: Some(19)
            },
            &history3,
            |lost| {
                invalidated3.push(lost);
                true
            }
        ));
        assert_eq!(invalidated3, vec![120, 130, 140]);

        // If any dirty frame fails to invalidate, must return false to trigger forced IDR.
        let mut calls = 0;
        assert!(!recover_reference(
            RfiRequest {
                last_good_frame_id: Some(19)
            },
            &history3,
            |_| {
                calls += 1;
                calls != 2
            }
        ));
        assert_eq!(calls, 2);

        // missing_count >= 4 (evicted from 4-frame DPB): must return false without invalidating.
        let history4 = VecDeque::from([(19, 110), (20, 120), (21, 130), (22, 140), (23, 150)]);
        assert!(!recover_reference(
            RfiRequest {
                last_good_frame_id: Some(19)
            },
            &history4,
            |_| panic!("missing_count >= 4 must trigger IDR directly")
        ));

        // missing_count == 0, unknown frame_id, and None must return false.
        assert!(!recover_reference(
            RfiRequest {
                last_good_frame_id: Some(23)
            },
            &history4,
            |_| panic!("missing_count == 0 must trigger IDR")
        ));
        assert!(!recover_reference(
            RfiRequest {
                last_good_frame_id: Some(999)
            },
            &history4,
            |_| panic!("unknown frame_id must trigger IDR")
        ));
        assert!(!recover_reference(
            RfiRequest {
                last_good_frame_id: None
            },
            &history,
            |_| panic!("None requires IDR")
        ));
    }

    #[test]
    fn active_mute_is_restored_on_drop() {
        static RESTORES: AtomicUsize = AtomicUsize::new(0);
        fn restore() -> bool {
            RESTORES.fetch_add(1, Ordering::Relaxed);
            true
        }
        let mut mute = HostMute {
            active: false,
            restore,
        };
        let mut enabled = false;
        mute.apply(|| {
            enabled = true;
            Ok(())
        })
        .unwrap();
        assert!(enabled && mute.active);
        drop(mute);
        assert_eq!(RESTORES.load(Ordering::Relaxed), 1);
    }

    fn process_cpu_time_100ns() -> u64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe {
            let _ = GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            );
        }
        let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        to_u64(kernel) + to_u64(user)
    }

    #[test]
    #[ignore]
    fn m2_rtx4060_hardware_capture_2k_120hz_rfi_and_idle_cpu_gate() -> Result<()> {
        let displays = enumerate_displays()?;
        let primary = displays
            .iter()
            .find(|d| d.info.primary)
            .or(displays.first())
            .context("no display found")?;
        println!(
            "Display: {} ({}x{} @{}Hz, adapter={})",
            primary.info.name,
            primary.info.width,
            primary.info.height,
            primary.info.refresh_hz,
            primary.adapter_name
        );

        let color = ColorMode {
            full_range: true,
            hdr10: false,
            yuv444: false,
            width: 2560,
            height: 1440,
        };
        let mut path = CapturePath::new(primary.info.index, None, Codec::H265, 120, 24_000, color, true)?;
        println!(
            "Init OK (single pass): backend={}, encoder={}, hw={}, zero_copy={}, rfi_enabled={}, out={}x{}",
            path.source.backend_name,
            path.encoder.encoder_name,
            path.encoder.is_hardware,
            path.encoder.is_zero_copy_d3d11,
            path.encoder.rfi_enabled,
            path.width,
            path.height
        );
        assert_eq!(path.source.backend_name, "DXGI", "unexpected fallback away from DXGI");
        assert!(path.encoder.is_hardware, "expected hardware encoder");
        assert!(path.encoder.is_zero_copy_d3d11, "expected zero-copy D3D11");
        assert!(
            path.encoder.encoder_name.contains("Native NVENC"),
            "expected Native NVENC, got {}",
            path.encoder.encoder_name
        );
        assert!(path.encoder.rfi_enabled, "expected NVENC RFI enabled");

        // Ensure at least one initial DXGI desktop surface is captured before 120Hz loop
        let init_deadline = Instant::now() + Duration::from_secs(2);
        while path.source.last_frame().is_none() && Instant::now() < init_deadline {
            let _ = path.source.capture_frame(50)?;
        }
        assert!(path.source.last_frame().is_some(), "missing initial DXGI frame");

        let mut timer = HighResFrameTimer::new(120)?;
        let mut history: VecDeque<(u32, u64)> = VecDeque::with_capacity(256);
        let mut tick_us: Vec<f64> = Vec::with_capacity(400);
        let mut prev_tick = Instant::now();
        let start = prev_tick;
        let run_for = Duration::from_secs(3);

        let mut frame_id = 0u32;
        let mut encoded_frames = 0u32;
        let mut total_bytes = 0usize;
        let mut dxgi_new = 0u32;
        let mut dxgi_timeout = 0u32;
        let mut rfi_invoked = false;
        let mut rfi_ok = false;
        let mut post_rfi_frames = 0u32;

        while start.elapsed() < run_for {
            timer.wait_next();
            let now = Instant::now();
            if encoded_frames > 0 {
                tick_us.push(now.duration_since(prev_tick).as_secs_f64() * 1_000_000.0);
            }
            prev_tick = now;

            let tex = match path.source.capture_frame(0)? {
                CaptureResult::Frame(tex) => {
                    dxgi_new += 1;
                    tex
                }
                CaptureResult::Timeout => {
                    dxgi_timeout += 1;
                    path.source.last_frame().context("missing cached DXGI frame")?
                }
                CaptureResult::DeviceLost => anyhow::bail!("unexpected DXGI DeviceLost"),
            };

            let ts_us = start.elapsed().as_micros() as u64;
            for frame in path
                .encoder
                .encode_d3d11_texture(&path.source.context, &tex, ts_us)?
            {
                frame_id = frame_id.wrapping_add(1);
                encoded_frames += 1;
                total_bytes += frame.data.len();
                if rfi_ok {
                    post_rfi_frames += 1;
                }
                history.push_back((frame_id, frame.timestamp_us));
                if history.len() > 240 {
                    history.pop_front();
                }
            }

            if !rfi_invoked && encoded_frames >= 60 && history.len() >= 10 {
                rfi_invoked = true;
                let good_id = frame_id.saturating_sub(2);
                rfi_ok = recover_reference(
                    RfiRequest {
                        last_good_frame_id: Some(good_id),
                    },
                    &history,
                    |lost_ts| path.encoder.invalidate_ref_frame(lost_ts),
                );
            }
        }
        let elapsed_s = start.elapsed().as_secs_f64();
        let output_fps = f64::from(encoded_frames) / elapsed_s;
        tick_us.sort_by(|a, b| a.total_cmp(b));
        let avg_ms = tick_us.iter().sum::<f64>() / (tick_us.len().max(1) as f64) / 1000.0;
        let p50_ms = tick_us[tick_us.len() / 2] / 1000.0;
        let p95_ms = tick_us[(tick_us.len() * 95) / 100] / 1000.0;
        let p99_ms = tick_us[(tick_us.len() * 99) / 100] / 1000.0;
        let max_ms = *tick_us.last().unwrap_or(&0.0) / 1000.0;

        println!(
            "3s 2K@120Hz Capture+NVENC: encoded={} frames in {:.3}s ({:.2} fps), bytes={}, dxgi_new={}, dxgi_timeout={}",
            encoded_frames, elapsed_s, output_fps, total_bytes, dxgi_new, dxgi_timeout
        );
        println!(
            "HighResFrameTimer(120) intervals: avg={:.3}ms p50={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms (target=8.333ms)",
            avg_ms, p50_ms, p95_ms, p99_ms, max_ms
        );
        println!(
            "NVENC RFI: invoked={}, ok={}, post_rfi_frames={}",
            rfi_invoked, rfi_ok, post_rfi_frames
        );

        assert!(output_fps >= 118.0, "output fps {output_fps:.2} < 118.0");
        assert!(total_bytes > 50_000, "unexpectedly small bitstream {total_bytes}");
        assert!(rfi_invoked && rfi_ok, "NVENC invalidate_ref_frame failed");
        assert!(post_rfi_frames >= 250, "expected >=250 frames after RFI, got {post_rfi_frames}");
        drop(path);

        // Verify idle non-streaming host background loops have no CPU busy-spin
        let temp_dir = std::env::temp_dir().join(format!("strata-idle-cpu-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&temp_dir)?;
        let store = lumadesk_net::HostStateStore::load_or_create(temp_dir.join("host.json"));
        let mut settings = store.settings();
        settings.signaling_mode = "direct_only".into();
        store.update_settings(settings);
        let server = Arc::new(HostServer::new(store));
        let group = crate::device_group::DeviceGroup::new(server.clone());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let t1 = rt.spawn(group.clone().run());
        let t2 = rt.spawn(group.clone().run_v5_lan());
        let t3 = rt.spawn(group.clone().run_v5_assist());
        std::thread::sleep(Duration::from_millis(200));

        let cpu_before = process_cpu_time_100ns();
        let wall_before = Instant::now();
        std::thread::sleep(Duration::from_millis(1500));
        let wall_100ns = (wall_before.elapsed().as_nanos() / 100) as f64;
        let cpu_delta = process_cpu_time_100ns().saturating_sub(cpu_before) as f64;
        let idle_cpu_pct = (cpu_delta / wall_100ns.max(1.0)) * 100.0;
        println!(
            "Idle host background threads CPU (1.5s wall, 1-core normalized): {:.3}%",
            idle_cpu_pct
        );
        assert!(
            idle_cpu_pct < 2.0,
            "idle background CPU too high: {idle_cpu_pct:.3}%"
        );

        t1.abort();
        t2.abort();
        t3.abort();
        drop(rt);
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn v5_0_3_normalized_resolution_avoids_spurious_nvenc_rebuild() {
        // Initial profile requested (0, 0) on a 2560x1440 monitor -> actual output is 2560x1440.
        // Client quality payload with explicit (2560, 1440) and identical fps/codec/color must NOT trigger DXGI+NVENC rebuild.
        assert!(!should_rebuild_capture_path(
            2560,
            1440,
            (true, false, false, 0, 0),
            60,
            Codec::H265,
            (true, false, false, 2560, 1440),
            60,
            Codec::H265,
        ));
        // Repeated explicit (1920, 1080) must also not rebuild.
        assert!(!should_rebuild_capture_path(
            2560,
            1440,
            (true, false, false, 1920, 1080),
            60,
            Codec::H265,
            (true, false, false, 1920, 1080),
            60,
            Codec::H265,
        ));
        // Actual changes to resolution, fps, 4:4:4, or codec DO rebuild.
        assert!(should_rebuild_capture_path(
            2560,
            1440,
            (true, false, false, 0, 0),
            60,
            Codec::H265,
            (true, false, false, 1920, 1080),
            60,
            Codec::H265,
        ));
        assert!(should_rebuild_capture_path(
            2560,
            1440,
            (true, false, false, 0, 0),
            60,
            Codec::H265,
            (true, false, false, 2560, 1440),
            120,
            Codec::H265,
        ));
        assert!(should_rebuild_capture_path(
            2560,
            1440,
            (true, false, false, 0, 0),
            60,
            Codec::H265,
            (true, false, true, 2560, 1440),
            60,
            Codec::H265,
        ));
    }

    #[test]
    fn v5_1_0_window_sources_metadata_and_minimized_release_filter() {
        let info = lumadesk_proto::control::CaptureWindowInfo {
            hwnd: 0x12345,
            title: "Notepad".into(),
            process_name: "notepad.exe".into(),
            width: 1280,
            height: 720,
        };
        let v = serialize_capture_window_json(&info);
        assert_eq!(v["hwnd"], "74565");
        assert_eq!(v["title"], "Notepad");
        assert_eq!(v["process_name"], "notepad.exe");
        assert_eq!(v["width"], 1280);
        assert_eq!(v["height"], 720);

        let fallback_info = lumadesk_proto::control::CaptureWindowInfo {
            hwnd: 99,
            title: "Untitled".into(),
            process_name: String::new(),
            width: 0,
            height: 0,
        };
        let v_fb = serialize_capture_window_json(&fallback_info);
        assert_eq!(v_fb["process_name"], "");
        assert_eq!(v_fb["width"], 0);
        assert_eq!(v_fb["height"], 0);

        // Minimized window (Some(None)) drops press/move events but keeps release events
        let batch = vec![
            InputEvent::MouseMoveAbs { x_norm: 100, y_norm: 200 },
            InputEvent::MouseButton { button: 1, down: true },
            InputEvent::MouseButton { button: 1, down: false },
            InputEvent::KeyEvent { vk: 65, scancode: 30, down: true, extended: false },
            InputEvent::KeyEvent { vk: 65, scancode: 30, down: false, extended: false },
        ];
        let (filtered, rect) = filter_input_for_window(batch.clone(), Some(None));
        assert!(rect.is_none());
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.is_release()));

        // Active window (Some(Some(rect))) preserves all events and returns rect
        let r = windows::Win32::Foundation::RECT { left: 10, top: 20, right: 810, bottom: 620 };
        let (full, ret_rect) = filter_input_for_window(batch, Some(Some(r)));
        assert_eq!(full.len(), 5);
        assert_eq!(ret_rect.unwrap().right, 810);
    }

    #[test]
    fn v5_1_1_monotonic_audio_pts_produces_exact_480_sample_offsets() {
        let pts_samples = std::sync::atomic::AtomicU64::new(0);
        let pts0 = next_audio_pts_48khz(&pts_samples);
        let pts1 = next_audio_pts_48khz(&pts_samples);
        let pts2 = next_audio_pts_48khz(&pts_samples);
        assert_eq!(pts0, 0);
        assert_eq!(pts1, 480);
        assert_eq!(pts2, 960);
        assert_eq!(pts1.wrapping_sub(pts0), 480);
        assert_eq!(pts2.wrapping_sub(pts1), 480);
    }
}
