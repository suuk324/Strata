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
use lumadesk_net::server::HostServer;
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
}

impl CaptureWorker {
    pub fn start(server: Arc<HostServer>, codec: Codec) -> Result<Self> {
        let (tx, frames) = mpsc::channel(36);
        let (commands, rx) = mpsc::channel(128);
        let stop = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_release = release.clone();
        std::thread::Builder::new()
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
        })
    }

    pub fn command(&self, command: CaptureCommand) {
        if matches!(command, CaptureCommand::Release) || self.commands.try_send(command).is_err() {
            self.release.store(true, Ordering::Release);
        }
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

struct CapturePath {
    source: ScreenCapturer,
    encoder: VideoEncoder,
}

impl CapturePath {
    fn new(
        display: u32,
        window: Option<u64>,
        codec: Codec,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self> {
        let source = match window {
            Some(hwnd) => ScreenCapturer::new_for_window(display, hwnd)?,
            None => ScreenCapturer::new(display)?,
        };
        let (width, height) = source.native_size();
        let config = EncoderConfig {
            codec: if codec == Codec::H265 {
                VideoCodecId::Hevc
            } else {
                VideoCodecId::H264
            },
            src_width: width,
            src_height: height,
            out_width: width,
            out_height: height,
            fps,
            bitrate_kbps: bitrate,
            full_range: false,
            hdr10: false,
            yuv444: false,
        };
        let encoder = VideoEncoder::new(config, Some(&source.device), Some(&source.context))?;
        Ok(Self { source, encoder })
    }
}

fn capture(
    server: Arc<HostServer>,
    codec: Codec,
    tx: &mpsc::Sender<CaptureFrame>,
    mut commands: mpsc::Receiver<CaptureCommand>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
) -> Result<()> {
    let settings = server.store.settings();
    let displays = enumerate_displays()?;
    let mut display = displays
        .iter()
        .find(|item| item.info.primary)
        .or(displays.first())
        .context("未找到可捕获的显示器")?
        .info
        .index;
    let fps = settings.max_fps.clamp(15, 120);
    let mut bitrate = settings.default_bitrate_kbps.clamp(500, 50_000);
    let mut path = CapturePath::new(display, None, codec, fps, bitrate)?;
    let mut injector = InputInjector::new(path.source.target.rect);
    let mut window = None;
    let mut keyframe = true;
    let started = Instant::now();
    let mut audio = None;
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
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
                    path.encoder.set_bitrate_kbps(kbps);
                }
                CaptureCommand::Display(index) => {
                    if let Ok(next) = CapturePath::new(index, None, codec, fps, bitrate) {
                        injector.release_all();
                        injector.set_display_rect(next.source.target.rect);
                        display = index;
                        window = None;
                        path = next;
                        keyframe = true;
                    }
                }
                CaptureCommand::Window(hwnd) => {
                    if let Ok(next) = CapturePath::new(display, Some(hwnd), codec, fps, bitrate) {
                        if let Some(rect) = next.source.current_window_rect(hwnd) {
                            injector.release_all();
                            injector.set_display_rect(rect);
                            window = Some(hwnd);
                            path = next;
                            keyframe = true;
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
                        let Some(rect) = path.source.current_window_rect(hwnd) else {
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

        if last_frame.elapsed() < interval {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let texture = match path.source.capture_frame(8)? {
            CaptureResult::Frame(texture) => Some(texture),
            CaptureResult::Timeout
                if keyframe || last_frame.elapsed() >= Duration::from_millis(500) =>
            {
                path.source.last_frame()
            }
            CaptureResult::Timeout => None,
            CaptureResult::DeviceLost => {
                path = CapturePath::new(display, window, codec, fps, bitrate)?;
                keyframe = true;
                None
            }
        };
        if let Some(texture) = texture {
            if keyframe {
                path.encoder.force_keyframe();
            }
            keyframe = false;
            let timestamp = started.elapsed().as_micros() as u64;
            for frame in
                path.encoder
                    .encode_d3d11_texture(&path.source.context, &texture, timestamp)?
            {
                if tx
                    .try_send(CaptureFrame::Video(codec, frame.timestamp_us, frame.data))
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
