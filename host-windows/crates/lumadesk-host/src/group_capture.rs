use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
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
use lumadesk_proto::media::{InputEvent, VideoCodecId};
use serde_json::{json, Value};
use strata_core::rtc::Codec;
use tokio::sync::mpsc;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub enum CaptureFrame {
    Video(Codec, u64, Vec<u8>),
    Audio(u64, Vec<u8>),
    Control(Value),
    Failed(String),
}

pub enum CaptureCommand {
    Keyframe,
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
    HostMute(bool),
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
    commands: mpsc::Sender<CaptureCommand>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn start(server: Arc<HostServer>, codec: Codec) -> Result<Self> {
        let (tx, frames) = mpsc::channel(36);
        let (commands, rx) = mpsc::channel(128);
        let stop = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_release = release.clone();
        let thread = std::thread::Builder::new()
            .name("strata-webrtc-capture".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let result = capture(server, codec, &tx, rx, worker_stop, worker_release);
                if let Err(error) = result {
                    let _ = tx.try_send(CaptureFrame::Failed(format!("{error:#}")));
                }
                if com.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })?;
        Ok(Self {
            frames,
            commands,
            stop,
            release,
            thread: Some(thread),
        })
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

#[derive(Default)]
struct PrivacyCurtain(bool);

impl Drop for PrivacyCurtain {
    fn drop(&mut self) {
        if self.0 {
            disable_privacy_curtain();
        }
    }
}

#[derive(Default)]
struct HostMute(bool);

impl Drop for HostMute {
    fn drop(&mut self) {
        if self.0 {
            lumadesk_audio::mute::restore_original_audio_endpoint();
        }
    }
}

struct CapturePath {
    source: ScreenCapturer,
    encoder: VideoEncoder,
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
    ) -> Result<Self> {
        let create = |hdr10| match window {
            Some(hwnd) => ScreenCapturer::new_for_window(display, hwnd),
            None => ScreenCapturer::new_with_options(display, hdr10, true),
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

    fn format(&self) -> CaptureFrame {
        CaptureFrame::Control(json!({
            "type": "format", "width": self.width, "height": self.height, "full_range": self.full_range,
            "hdr10": self.encoder.is_hdr10, "yuv444": self.encoder.is_yuv444,
        }))
    }
}

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

struct HighResTimerGuard;

impl HighResTimerGuard {
    fn new() -> Self {
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

fn capture(
    server: Arc<HostServer>,
    mut codec: Codec,
    tx: &mpsc::Sender<CaptureFrame>,
    mut commands: mpsc::Receiver<CaptureCommand>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
) -> Result<()> {
    let _timer_guard = HighResTimerGuard::new();
    let settings = server.store.settings();
    let displays = enumerate_displays()?;
    let mut display = displays
        .iter()
        .find(|item| item.info.primary)
        .or(displays.first())
        .context("未找到可捕获的显示器")?
        .info
        .index;
    let mut fps = settings.max_fps.clamp(15, 120);
    let mut bitrate = settings.default_bitrate_kbps.clamp(500, 50_000);
    let mut color = ColorMode::default();
    let mut path = Some(CapturePath::new(display, None, codec, fps, bitrate, color)?);
    let mut format_changed = true;
    let mut privacy = PrivacyCurtain::default();
    let mut host_mute = HostMute::default();
    let mut injector = InputInjector::new(path.as_ref().unwrap().source.target.rect);
    let mut window = None;
    let mut keyframe = true;
    let started = Instant::now();
    let mut audio = None;
    let mut interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let mut last_frame = Instant::now();
    let mut last_input = Instant::now();
    let mut last_pad_input = last_input;
    let mut gamepad = None;
    let mut gamepad_retry = last_input;
    while !stop.load(Ordering::Acquire) {
        let settings = server.store.settings();
        if !settings.allow_remote_control
            || settings.require_manual_approval
            || server.store.telemetry().connected
        {
            break;
        }
        let release_pending = release.swap(false, Ordering::AcqRel);
        if release_pending
            || !settings.allow_input_control
            || last_input.elapsed() > Duration::from_secs(3)
        {
            if release_pending {
                while commands.try_recv().is_ok() {}
            }
            injector.release_all();
            gamepad.take();
        }
        if last_pad_input.elapsed() > Duration::from_millis(750) {
            gamepad.take();
        }
        if settings.audio_enabled && audio.is_none() {
            let mut opus = LowLatencyOpusEncoder::new(128_000)?;
            let audio_tx = tx.clone();
            audio = Some(AudioCapturer::start(move |pcm| {
                if let Ok(bytes) = opus.encode_10ms_stereo(pcm) {
                    let _ = audio_tx.try_send(CaptureFrame::Audio(
                        started.elapsed().as_micros() as u64,
                        bytes,
                    ));
                }
            })?);
        } else if !settings.audio_enabled {
            audio.take();
        }
        while let Ok(command) = commands.try_recv() {
            match command {
                CaptureCommand::Keyframe => keyframe = true,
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
                    if next_color != color || fps != next_fps || codec != next_codec {
                        // Drop existing DXGI OutputDuplication before re-creating so Windows
                        // never rejects DuplicateOutput and forces a fallback to slower WGC.
                        path.take();
                        match CapturePath::new(
                            display, window, next_codec, next_fps, bitrate, next_color,
                        ) {
                            Ok(next) => {
                                path = Some(next);
                                color = next_color;
                                codec = next_codec;
                                fps = next_fps;
                                interval = Duration::from_secs_f64(1.0 / f64::from(fps));
                                format_changed = true;
                                keyframe = true;
                            }
                            Err(_) => {
                                path = Some(CapturePath::new(
                                    display, window, codec, fps, bitrate, color,
                                )?);
                            }
                        }
                    }
                }
                CaptureCommand::Privacy(mode) if settings.allow_input_control => {
                    apply_privacy_mode(&mode);
                    privacy.0 = mode != "off";
                    let _ =
                        tx.try_send(CaptureFrame::Control(json!({"type":"privacy","mode":mode})));
                }
                CaptureCommand::HostMute(mute) if settings.allow_input_control => {
                    if mute && !host_mute.0 {
                        match lumadesk_audio::mute::enable_host_mute() {
                            Ok(_) => host_mute.0 = true,
                            Err(error) => {
                                lumadesk_audio::mute::restore_original_audio_endpoint();
                                let _ = tx.try_send(CaptureFrame::Control(
                                    json!({"type":"notice","message":error.to_string()}),
                                ));
                            }
                        }
                    } else if !mute && host_mute.0 {
                        lumadesk_audio::mute::restore_original_audio_endpoint();
                        host_mute.0 = false;
                    }
                    let _ = tx.try_send(CaptureFrame::Control(
                        json!({"type":"host_mute","muted":host_mute.0}),
                    ));
                }
                CaptureCommand::Display(index) => {
                    path.take();
                    match CapturePath::new(index, None, codec, fps, bitrate, color) {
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
                                display, window, codec, fps, bitrate, color,
                            )?);
                        }
                    }
                }
                CaptureCommand::Window(hwnd) => {
                    path.take();
                    match CapturePath::new(display, Some(hwnd), codec, fps, bitrate, color) {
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
                                    display, window, codec, fps, bitrate, color,
                                )?);
                            }
                        }
                        Err(_) => {
                            path = Some(CapturePath::new(
                                display, window, codec, fps, bitrate, color,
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
                        .map(|item| json!({"hwnd":item.hwnd.to_string(),"title":item.title}))
                        .collect();
                    let _ = tx.try_send(CaptureFrame::Control(
                        json!({"type":"sources","displays":displays,"windows":windows}),
                    ));
                }
                CaptureCommand::Input(events)
                    if settings.allow_input_control
                        && server.store.settings().allow_input_control =>
                {
                    if let Some(hwnd) = window {
                        let Some(rect) = path.as_ref().unwrap().source.current_window_rect(hwnd) else {
                            continue;
                        };
                        injector.set_display_rect(rect);
                    }
                    for event in &events {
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
                        } else {
                            injector.apply_event(event);
                        }
                    }
                    last_input = Instant::now();
                }
                CaptureCommand::Release => {
                    injector.release_all();
                    gamepad.take();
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

        let elapsed = last_frame.elapsed();
        if elapsed < interval {
            let rem = interval - elapsed;
            if rem > Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(1));
            } else {
                std::thread::yield_now();
            }
            continue;
        }
        let texture = match path.as_mut().unwrap().source.capture_frame(8)? {
            CaptureResult::Frame(texture) => Some(texture),
            CaptureResult::Timeout
                if keyframe || last_frame.elapsed() >= Duration::from_millis(500) =>
            {
                path.as_ref().unwrap().source.last_frame()
            }
            CaptureResult::Timeout => None,
            CaptureResult::DeviceLost => {
                path.take();
                path = Some(CapturePath::new(
                    display, window, codec, fps, bitrate, color,
                )?);
                format_changed = true;
                keyframe = true;
                None
            }
        };
        if format_changed {
            if tx.try_send(path.as_ref().unwrap().format()).is_err() {
                continue;
            }
            format_changed = false;
        }
        if let Some(texture) = texture {
            let p = path.as_mut().unwrap();
            if keyframe {
                p.encoder.force_keyframe();
            }
            keyframe = false;
            let timestamp = started.elapsed().as_micros() as u64;
            for frame in p.encoder.encode_d3d11_texture(&p.source.context, &texture, timestamp)? {
                if tx
                    .try_send(CaptureFrame::Video(
                        p.codec,
                        frame.timestamp_us,
                        frame.data,
                    ))
                    .is_err()
                {
                    keyframe = true;
                    break;
                }
            }
            last_frame = Instant::now();
        }
    }
    injector.release_all();
    Ok(())
}
