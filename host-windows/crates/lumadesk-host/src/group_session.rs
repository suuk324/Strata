use std::collections::{HashMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use lumadesk_capture::{capture_desktop_thumbnail_jpeg, capture_window_thumbnail_jpeg};
use lumadesk_input::{
    get_clipboard_image_png, lock_workstation, set_clipboard_image_png, switch_foreground_ime_english,
    MAX_CLIPBOARD_IMAGE_BYTES,
};
use lumadesk_net::apps::{enumerate_quick_launch_apps, launch_quick_app_by_id};
use lumadesk_net::file_transfer::{
    file_failure, list_directory, ActiveDownload, FileTransferManager,
};
use lumadesk_net::privacy::disable_privacy_curtain;
use lumadesk_net::server::{
    sha256_bytes, spawn_clipboard_watcher, HostServer, MicUplinkController, MicUplinkReport,
    OutboundClipboard,
};
use lumadesk_net::terminal::{TerminalCommand, TerminalEvent, TerminalWorker};
use lumadesk_proto::control::{
    decode_control_payload, ControlMsgType, FileChunkMsg, FileCompleteMsg, FileDownloadReq,
    FileUploadInit, TerminalOpenMsg, TerminalStatusKind, TerminalStatusMsg, ThumbnailResponse,
};
use lumadesk_proto::media::InputEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strata_core::v5::{
    pacer::PacerTx,
    session::{ReliableStream, Route, Session, V5Telemetry},
    signal::StreamMode,
};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::group_capture::{CaptureCommand, CaptureWorker, Codec};
mod v5;
pub use v5::{telemetry_json, HostRoute};

const IMAGE_CLIPBOARD_CHUNK_BYTES: usize = 96 * 1024;
const IMAGE_CLIPBOARD_MAX_CHUNKS: usize = 64;

#[derive(Default)]
struct ImageClipboardAssembler {
    id: String,
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    total_bytes: usize,
}

impl ImageClipboardAssembler {
    fn push(&mut self, id: String, index: usize, total: usize, data_b64: &str) -> Option<Vec<u8>> {
        if id.is_empty() || total == 0 || total > IMAGE_CLIPBOARD_MAX_CHUNKS || index >= total {
            return None;
        }
        let raw = STANDARD.decode(data_b64).ok()?;
        if raw.len() > IMAGE_CLIPBOARD_CHUNK_BYTES {
            return None;
        }
        if self.id != id || self.total != total {
            self.id = id;
            self.total = total;
            self.parts = vec![None; total];
            self.received = 0;
            self.total_bytes = 0;
        }
        if self.parts[index].is_some() {
            return None;
        }
        let next_bytes = self.total_bytes.checked_add(raw.len())?;
        if next_bytes > MAX_CLIPBOARD_IMAGE_BYTES {
            self.reset();
            return None;
        }
        self.total_bytes = next_bytes;
        self.parts[index] = Some(raw);
        self.received += 1;
        if self.received != self.total {
            return None;
        }
        let mut combined = Vec::with_capacity(self.total_bytes);
        for part in self.parts.drain(..) {
            combined.extend_from_slice(&part?);
        }
        self.reset();
        Some(combined)
    }

    fn reset(&mut self) {
        self.id.clear();
        self.total = 0;
        self.parts.clear();
        self.received = 0;
        self.total_bytes = 0;
    }
}

pub struct HostSession {
    pub remote: String,
    pub id: String,
    wire: Session,
    server: Arc<HostServer>,
    mode: StreamMode,
    capture: Option<CaptureWorker>,
    disconnect_requested_at: Option<Instant>,
    cleaned: bool,
    bitrate_limit: u32,
    effective_bitrate: u32,
    pacer_tx: Option<PacerTx>,
    current_route: Route,
    current_full_range: bool,
    current_hdr10: bool,
    current_yuv444: bool,
    current_width: u32,
    current_height: u32,
    current_fps: u32,
    current_codec: Codec,
    last_rfi_sent: u64,
    consecutive_rfi_periods: u64,
    last_aimd_adjust: Instant,
    preempt_rx: Option<tokio::sync::oneshot::Receiver<String>>,
    host_disconnect_rx: Option<tokio::sync::oneshot::Receiver<()>>,
    outbound_control: VecDeque<Value>,
    mic_sequence: u32,
    mic_generation: u32,
    route_drained: bool,
    locally_approved: bool,
    clip_stop: Arc<AtomicBool>,
    clip_rx: Option<mpsc::Receiver<OutboundClipboard>>,
    last_remote_clip: Arc<Mutex<String>>,
    last_remote_img_hash: Arc<Mutex<[u8; 32]>>,
    image_clip_assembler: ImageClipboardAssembler,
    file_manager: FileTransferManager,
    file_download: Option<ActiveDownload>,
    next_download_chunk: Instant,
    terminals: HashMap<u32, TerminalWorker>,
    terminal_events_tx: mpsc::Sender<(u32, TerminalEvent)>,
    terminal_events_rx: mpsc::Receiver<(u32, TerminalEvent)>,
    mic_uplink: MicUplinkController,
    async_control_tx: mpsc::Sender<Value>,
    async_control_rx: mpsc::Receiver<Value>,
    thumbnail_inflight: Arc<AtomicBool>,
    last_host_state_json: Option<Vec<u8>>,
    last_host_state_poll: Instant,
}

pub fn pacer_rate_kbps(route: Route, encoder_kbps: u32) -> u32 {
    let encoder_kbps = encoder_kbps.clamp(500, 50_000);
    match route {
        Route::Lan => encoder_kbps.saturating_mul(3).max(150_000),
        Route::Wan | Route::Relay => encoder_kbps
            .saturating_mul(15)
            .saturating_div(10)
            .max(encoder_kbps.saturating_add(4_000))
            .min(60_000),
    }
}

pub fn compute_aimd_bitrate(
    current: u32,
    limit: u32,
    loss_pct: f64,
    consecutive_rfi_periods: u64,
) -> u32 {
    let limit = limit.clamp(500, 50_000);
    let floor = limit.min(2_500);
    let current = current.clamp(floor, limit);
    if loss_pct >= 4.0 || consecutive_rfi_periods >= 2 {
        ((current * 4) / 5).max(floor)
    } else if loss_pct <= 0.5 && consecutive_rfi_periods == 0 && current < limit {
        let step = (limit / 8).clamp(1_000, 3_000);
        current.saturating_add(step).min(limit)
    } else {
        current
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Disconnect,
    Keyframe,
    Display {
        index: u32,
    },
    Window {
        #[serde(default, deserialize_with = "deserialize_hwnd_string")]
        hwnd: String,
    },
    Sources,
    Input {
        events: Vec<InputEvent>,
    },
    ReleaseInput,
    InputKeepalive,
    SetClipboard {
        text: String,
    },
    GetClipboard,
    ImageClipboard {
        id: String,
        index: usize,
        total: usize,
        data_b64: String,
    },
    Quality {
        bitrate_kbps: Option<u32>,
        full_range: Option<bool>,
        hdr10: Option<bool>,
        yuv444: Option<bool>,
        width: Option<u32>,
        height: Option<u32>,
        fps: Option<u32>,
        codec: Option<String>,
    },
    Privacy {
        mode: String,
    },
    Lock,
    PowerAction {
        action: String,
    },
    SendCtrlAltDel,
    HostMute {
        mute: bool,
    },
    GameImeEnglish {
        #[serde(default)]
        enabled: Option<bool>,
    },
    AppListReq,
    LaunchAppReq {
        id: String,
        #[allow(dead_code)]
        path: Option<String>,
    },
    ThumbnailReq {
        #[serde(default)]
        hwnd: Option<String>,
    },
    FileListReq {
        path: String,
    },
    FileDownloadReq {
        transfer_id: String,
        remote_path: String,
        offset: u64,
    },
    FileUploadInit {
        transfer_id: String,
        file_name: String,
        target_dir: Option<String>,
        total_size: u64,
        offset: u64,
    },
    FileChunk {
        transfer_id: String,
        offset: u64,
        data_b64: String,
    },
    FileComplete {
        transfer_id: String,
        total_size: u64,
        sha256_hex: String,
        ok: bool,
        error: Option<String>,
    },
    TerminalOpen {
        term_id: u32,
        cols: u16,
        rows: u16,
        shell: Option<String>,
    },
    TerminalData {
        term_id: u32,
        data_b64: String,
    },
    TerminalResize {
        term_id: u32,
        cols: u16,
        rows: u16,
    },
    TerminalClose {
        term_id: u32,
    },
    RouteDrained {
        session_id: String,
    },
    MicStart {
        generation: u32,
    },
    MicStop {
        generation: u32,
    },
}

impl HostSession {
    fn control(&mut self, command: Control, server: &Arc<HostServer>) -> Result<()> {
        match command {
            Control::Disconnect => {
                if self.disconnect_requested_at.is_none() {
                    let audio_restored = self.cleanup_resources(server);
                    self.disconnect_requested_at = Some(Instant::now());
                    let _ = self.send_control(json!({
                        "type": "disconnected_ack",
                        "audio_restored": audio_restored,
                    }));
                }
            }
            Control::Keyframe => self.capture_command(CaptureCommand::Keyframe),
            Control::Display { index } => self.capture_command(CaptureCommand::Display(index)),
            Control::Window { hwnd } => {
                if let Ok(hwnd) = hwnd.parse() {
                    self.capture_command(CaptureCommand::Window(hwnd));
                }
            }
            Control::Sources => self.capture_command(CaptureCommand::Sources),
            Control::Input { events } => self.input(events),
            Control::InputKeepalive => self.capture_command(CaptureCommand::InputKeepalive),
            Control::ReleaseInput => self.capture_command(CaptureCommand::Release),
            Control::SetClipboard { text } if text.len() <= 131_072 => {
                *self.last_remote_clip.lock().unwrap() = text.clone();
                if self.mode == StreamMode::Headless && server.store.settings().allow_clipboard {
                    let _ = lumadesk_input::set_clipboard_text(&text);
                } else {
                    self.capture_command(CaptureCommand::SetClipboard(text));
                }
            }
            Control::GetClipboard => {
                if self.mode == StreamMode::Headless && server.store.settings().allow_clipboard {
                    if let Some(text) =
                        lumadesk_input::get_clipboard_text().filter(|value| value.len() <= 131_072)
                    {
                        self.send_control(json!({"type":"clipboard","text":text}))?;
                    }
                } else {
                    self.capture_command(CaptureCommand::GetClipboard);
                }
            }
            Control::ImageClipboard {
                id,
                index,
                total,
                data_b64,
            } if server.store.state().settings.allow_clipboard => {
                if let Some(png) = self.image_clip_assembler.push(id, index, total, &data_b64) {
                    let mut remote_hash = self.last_remote_img_hash.lock().unwrap();
                    if set_clipboard_image_png(&png).is_ok() {
                        *remote_hash = get_clipboard_image_png(MAX_CLIPBOARD_IMAGE_BYTES)
                            .map(|canonical| sha256_bytes(&canonical))
                            .unwrap_or_default();
                    }
                }
            }
            Control::Quality {
                bitrate_kbps,
                full_range,
                hdr10,
                yuv444,
                width,
                height,
                fps,
                codec,
            } => {
                if let Some(kbps) = bitrate_kbps {
                    let next_limit = kbps.clamp(500, 50_000);
                    let limit_changed = next_limit != self.bitrate_limit;
                    self.bitrate_limit = next_limit;
                    self.effective_bitrate = if self.current_route == Route::Lan {
                        self.bitrate_limit
                    } else if limit_changed {
                        self.bitrate_limit.min(self.effective_bitrate.max(12_000))
                    } else {
                        self.effective_bitrate.min(self.bitrate_limit)
                    };
                    if limit_changed {
                        self.last_aimd_adjust = Instant::now();
                    }
                    self.update_bitrate();
                }
                let next_full_range = full_range.unwrap_or(self.current_full_range);
                let next_hdr10 = hdr10.unwrap_or(self.current_hdr10);
                let next_yuv444 = yuv444.unwrap_or(self.current_yuv444) && !next_hdr10;
                let next_width = width.unwrap_or(self.current_width);
                let next_height = height.unwrap_or(self.current_height);
                let next_fps = fps.unwrap_or(self.current_fps);
                let next_codec = match codec.as_deref() {
                    Some(c) if c.eq_ignore_ascii_case("hevc") => Codec::H265,
                    Some(c) if c.eq_ignore_ascii_case("h264") => Codec::H264,
                    _ => self.current_codec,
                };
                let format_changed = next_full_range != self.current_full_range
                    || next_hdr10 != self.current_hdr10
                    || next_yuv444 != self.current_yuv444
                    || next_width != self.current_width
                    || next_height != self.current_height
                    || next_fps != self.current_fps
                    || next_codec != self.current_codec;
                self.current_full_range = next_full_range;
                self.current_hdr10 = next_hdr10;
                self.current_yuv444 = next_yuv444;
                self.current_width = next_width;
                self.current_height = next_height;
                self.current_fps = next_fps;
                self.current_codec = next_codec;
                if format_changed {
                    self.capture_command(CaptureCommand::Format {
                        full_range: self.current_full_range,
                        hdr10: self.current_hdr10,
                        yuv444: self.current_yuv444,
                        width: self.current_width,
                        height: self.current_height,
                        fps: Some(self.current_fps),
                        codec: Some(self.current_codec),
                    });
                }
            }
            Control::Privacy { mode } if matches!(mode.as_str(), "off" | "black" | "wallpaper") => {
                if !server.store.settings().allow_input_control {
                    self.send_notice(
                        "ERR_CONTROL_DISABLED",
                        "电脑端已禁止远程控制操作（当前为仅观看模式）",
                    )?;
                } else {
                    self.capture_command(CaptureCommand::Privacy(mode));
                }
            }
            Control::Lock => self.capture_command(CaptureCommand::Lock),
            Control::PowerAction { action } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice(
                        "ERR_CONTROL_DISABLED",
                        "电脑端已禁止远程控制操作（当前为仅观看模式）",
                    )?;
                } else {
                    server
                        .store
                        .record_audit("power_action", &self.remote, &action);
                    match action.as_str() {
                        "lock" => {
                            let _ = lock_workstation();
                        }
                        "restart" => {
                            let _ = std::process::Command::new("shutdown")
                                .args(["/r", "/t", "3"])
                                .spawn();
                        }
                        "shutdown" => {
                            let _ = std::process::Command::new("shutdown")
                                .args(["/s", "/t", "3"])
                                .spawn();
                        }
                        _ => {}
                    }
                }
            }
            Control::HostMute { mute } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice(
                        "ERR_CONTROL_DISABLED",
                        "电脑端已禁止远程控制操作（当前为仅观看模式）",
                    )?;
                } else {
                    self.capture_command(CaptureCommand::HostMute(mute));
                }
            }
            Control::GameImeEnglish { enabled } => {
                if enabled != Some(false) && server.store.state().settings.auto_en_ime_in_game {
                    switch_foreground_ime_english();
                }
            }
            Control::SendCtrlAltDel if server.store.settings().allow_input_control => {
                if !lumadesk_net::server::send_sas_via_service_pipe() {
                    self.send_notice("ERR_NO_SVC", "发送 Ctrl+Alt+Del 需要安装 Strata 系统服务")?;
                }
            }
            Control::AppListReq => {
                let tx = self.async_control_tx.clone();
                tokio::spawn(async move {
                    if let Ok(apps) = tokio::task::spawn_blocking(enumerate_quick_launch_apps).await
                    {
                        let _ = tx
                            .send(json!({"type": "app_list_resp", "apps": apps}))
                            .await;
                    }
                });
            }
            Control::LaunchAppReq { id, .. } => {
                if !server.store.settings().allow_input_control {
                    self.send_notice(
                        "ERR_CONTROL_DISABLED",
                        "电脑端已禁止远程控制操作（当前为仅观看模式）",
                    )?;
                } else {
                    let tx = self.async_control_tx.clone();
                    tokio::spawn(async move {
                        let app_id = id.clone();
                        match tokio::task::spawn_blocking(move || launch_quick_app_by_id(&app_id))
                            .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => {
                                let _ = tx
                                    .send(json!({"type": "notice", "code": "ERR_LAUNCH_APP", "message": format!("无法启动应用：{error}")}))
                                    .await;
                            }
                            Err(_) => {}
                        }
                    });
                }
            }
            Control::ThumbnailReq { hwnd } if self.mode == StreamMode::Stream => {
                if !self.thumbnail_inflight.swap(true, Ordering::AcqRel) {
                    let tx = self.async_control_tx.clone();
                    let inflight = self.thumbnail_inflight.clone();
                    let req_hwnd = hwnd.clone();
                    let parsed_hwnd = hwnd
                        .as_deref()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .filter(|&v| v > 0);
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(move || match parsed_hwnd {
                            Some(h) => capture_window_thumbnail_jpeg(h, 480, 270, 72)
                                .or_else(|_| capture_desktop_thumbnail_jpeg(480, 270, 72)),
                            None => capture_desktop_thumbnail_jpeg(480, 270, 72),
                        })
                        .await;
                        inflight.store(false, Ordering::Release);
                        if let Ok(Ok((jpeg, w, h))) = res {
                            let resp = ThumbnailResponse {
                                jpeg_b64: STANDARD.encode(jpeg),
                                width: w,
                                height: h,
                                hwnd: req_hwnd,
                            };
                            if let Ok(mut value) = serde_json::to_value(resp) {
                                if let Some(obj) = value.as_object_mut() {
                                    obj.insert("type".into(), json!("thumbnail_resp"));
                                    let _ = tx.send(value).await;
                                }
                            }
                        }
                    });
                }
            }
            Control::FileListReq { path } => {
                let allow = server.store.state().settings.allow_file_transfer;
                let tx = self.async_control_tx.clone();
                tokio::spawn(async move {
                    let resp = if allow {
                        let req_path = path.clone();
                        tokio::task::spawn_blocking(move || list_directory(&req_path))
                            .await
                            .unwrap_or_else(|_| lumadesk_proto::control::FileListResp {
                                path,
                                entries: Vec::new(),
                                error: Some("读取目录失败".into()),
                            })
                    } else {
                        lumadesk_proto::control::FileListResp {
                            path,
                            entries: Vec::new(),
                            error: Some("电脑端未开启文件传输".into()),
                        }
                    };
                    if let Ok(mut value) = serde_json::to_value(resp) {
                        if let Some(obj) = value.as_object_mut() {
                            obj.insert("type".into(), json!("file_list_resp"));
                            let _ = tx.send(value).await;
                        }
                    }
                });
            }
            Control::FileDownloadReq {
                transfer_id,
                remote_path,
                offset,
            } => {
                if !server.store.state().settings.allow_file_transfer {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "电脑端未开启文件传输".into()),
                    )?;
                } else if self.file_download.is_some() {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "已有下载任务进行中".into()),
                    )?;
                } else {
                    self.next_download_chunk = Instant::now();
                    self.file_download = Some(ActiveDownload::start(FileDownloadReq {
                        transfer_id,
                        remote_path,
                        offset,
                    }));
                }
            }
            Control::FileUploadInit {
                transfer_id,
                file_name,
                target_dir,
                total_size,
                offset,
            } => {
                let settings = server.store.state().settings;
                if !settings.allow_file_transfer {
                    self.send_typed_control(
                        "file_complete",
                        &file_failure(transfer_id, "电脑端未开启文件传输".into()),
                    )?;
                } else {
                    let init = FileUploadInit {
                        transfer_id: transfer_id.clone(),
                        file_name,
                        target_dir,
                        total_size,
                        offset,
                    };
                    match self
                        .file_manager
                        .init_upload(&init, &settings.file_save_dir)
                    {
                        Ok(()) => self.send_control(json!({
                            "type": "file_chunk_ack",
                            "transfer_id": transfer_id,
                            "offset": offset,
                        }))?,
                        Err(error) => self.send_typed_control(
                            "file_complete",
                            &file_failure(transfer_id, format!("无法开始上传: {error}")),
                        )?,
                    }
                }
            }
            Control::FileChunk {
                transfer_id,
                offset,
                data_b64,
            } => {
                if self.file_manager.has_upload(&transfer_id) {
                    let result = if server.store.state().settings.allow_file_transfer {
                        self.file_manager.write_upload_chunk(&FileChunkMsg {
                            transfer_id: transfer_id.clone(),
                            offset,
                            data_b64,
                        })
                    } else {
                        Err(anyhow::anyhow!("电脑端已关闭文件传输"))
                    };
                    match result {
                        Ok(()) => self.send_control(json!({
                            "type": "file_chunk_ack",
                            "transfer_id": transfer_id,
                            "offset": offset,
                        }))?,
                        Err(error) => {
                            self.file_manager.cancel_upload(&transfer_id);
                            self.send_typed_control(
                                "file_complete",
                                &file_failure(transfer_id, format!("上传中断: {error}")),
                            )?;
                        }
                    }
                }
            }
            Control::FileComplete {
                transfer_id,
                total_size,
                sha256_hex,
                ok,
                error,
            } => {
                if !ok
                    && self
                        .file_download
                        .as_ref()
                        .is_some_and(|job| job.transfer_id == transfer_id)
                {
                    self.file_download = None;
                }
                if self.file_manager.has_upload(&transfer_id) {
                    let done = FileCompleteMsg {
                        transfer_id: transfer_id.clone(),
                        total_size,
                        sha256_hex,
                        ok,
                        error,
                    };
                    let res = if server.store.state().settings.allow_file_transfer {
                        self.file_manager.finalize_upload(&done)
                    } else {
                        self.file_manager.cancel_upload(&transfer_id);
                        file_failure(transfer_id, "电脑端已关闭文件传输".into())
                    };
                    self.send_typed_control("file_complete", &res)?;
                }
            }
            Control::TerminalOpen {
                term_id,
                cols,
                rows,
                shell,
            } => {
                self.open_terminal(
                    server,
                    TerminalOpenMsg {
                        term_id,
                        cols,
                        rows,
                        shell,
                    },
                )?;
            }
            Control::TerminalData { term_id, data_b64 } => {
                if let Ok(bytes) = STANDARD.decode(data_b64) {
                    if bytes.len() <= 64 * 1024 {
                        self.submit_terminal(server, term_id, TerminalCommand::Write(bytes))?;
                    }
                }
            }
            Control::TerminalResize {
                term_id,
                cols,
                rows,
            } => {
                self.submit_terminal(server, term_id, TerminalCommand::Resize(cols, rows))?;
            }
            Control::TerminalClose { term_id } => {
                if self.terminals.remove(&term_id).is_some() {
                    self.send_terminal_status(term_id, TerminalStatusKind::Closed, None)?;
                }
            }
            Control::RouteDrained { session_id } if session_id == self.id => {
                self.route_drained = true;
            }
            Control::MicStart { generation } if self.mode == StreamMode::Stream => {
                if self.mic_uplink.accept_generation(generation) {
                    self.mic_generation = generation;
                }
            }
            Control::MicStop { generation } => {
                self.mic_uplink.stop_generation(generation);
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_background_streams(&mut self, server: &Arc<HostServer>, now: Instant) -> Result<()> {
        if self.cleaned {
            return Ok(());
        }
        let mut clip_items = Vec::new();
        if let Some(clip_rx) = &mut self.clip_rx {
            while let Ok(item) = clip_rx.try_recv() {
                clip_items.push(item);
            }
        }
        for item in clip_items {
            if server.store.state().settings.allow_clipboard {
                match item {
                    OutboundClipboard::Text(text) => {
                        let _ = self.send_control(json!({"type": "clipboard", "text": text}));
                    }
                    OutboundClipboard::ImagePng(png) => {
                        self.send_image_clipboard_chunks(&png)?;
                    }
                }
            }
        }
        let mut async_msgs = Vec::new();
        while let Ok(msg) = self.async_control_rx.try_recv() {
            async_msgs.push(msg);
        }
        for msg in async_msgs {
            self.send_control(msg)?;
        }
        let mut term_events = Vec::new();
        while let Ok(ev) = self.terminal_events_rx.try_recv() {
            term_events.push(ev);
        }
        for (term_id, event) in term_events {
            match event {
                TerminalEvent::Ready => {
                    self.send_terminal_status(term_id, TerminalStatusKind::Ready, None)?
                }
                TerminalEvent::Failed => self.send_terminal_status(
                    term_id,
                    TerminalStatusKind::Rejected,
                    Some("电脑端终端启动失败"),
                )?,
                TerminalEvent::Closed => self.send_terminal_status(
                    term_id,
                    TerminalStatusKind::Closed,
                    Some("电脑端终端进程已退出"),
                )?,
                TerminalEvent::Output(bytes) => {
                    if self.outbound_control.len() < 128 {
                        self.send_control(json!({
                            "type": "terminal_data",
                            "term_id": term_id,
                            "data_b64": STANDARD.encode(bytes),
                        }))?;
                    }
                }
            }
        }
        self.reap_terminals(server)?;
        if let Some(report) = self.mic_uplink.poll_state() {
            self.send_mic_report(report)?;
        }
        if !server.store.state().settings.allow_file_transfer {
            if let Some(job) = self.file_download.take() {
                self.send_typed_control(
                    "file_complete",
                    &file_failure(job.transfer_id, "电脑端已关闭文件传输".into()),
                )?;
            }
        } else {
            if now >= self.next_download_chunk && self.outbound_control.len() < 8 {
                if let Some(job) = self.file_download.as_mut() {
                    match job.next_message() {
                        Ok(Some(payload)) => {
                            if let Ok((kind, body)) = decode_control_payload(&payload) {
                                match kind {
                                    ControlMsgType::FileChunk => {
                                        if let Ok(chunk) =
                                            serde_json::from_slice::<FileChunkMsg>(body)
                                        {
                                            let total = self.bitrate_limit.clamp(500, 50_000);
                                            let bulk = if self.mode == StreamMode::Headless {
                                                total
                                            } else {
                                                total / 4
                                            };
                                            self.next_download_chunk = now
                                                + Duration::from_secs_f64(
                                                    (payload.len() as f64 * 8.0)
                                                        / (f64::from(bulk) * 1000.0),
                                                );
                                            self.send_typed_control("file_chunk", &chunk)?;
                                        }
                                    }
                                    ControlMsgType::FileComplete => {
                                        self.file_download = None;
                                        if let Ok(done) =
                                            serde_json::from_slice::<FileCompleteMsg>(body)
                                        {
                                            self.send_typed_control("file_complete", &done)?;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                            self.file_download = None
                        }
                        _ => {}
                    }
                }
            }
        }
        if now.duration_since(self.last_host_state_poll) >= Duration::from_secs(2) {
            self.last_host_state_poll = now;
            self.maybe_send_host_state(server, false)?;
        }
        Ok(())
    }

    fn send_image_clipboard_chunks(&mut self, png: &[u8]) -> Result<()> {
        if png.is_empty() || png.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            return Ok(());
        }
        let id = Uuid::new_v4().simple().to_string();
        let total = png.len().div_ceil(IMAGE_CLIPBOARD_CHUNK_BYTES);
        for (index, chunk) in png.chunks(IMAGE_CLIPBOARD_CHUNK_BYTES).enumerate() {
            self.send_control(json!({
                "type": "image_clipboard",
                "id": id,
                "index": index,
                "total": total,
                "data_b64": STANDARD.encode(chunk),
            }))?;
        }
        Ok(())
    }

    fn open_terminal(&mut self, server: &Arc<HostServer>, request: TerminalOpenMsg) -> Result<()> {
        let id = request.term_id;
        self.reap_terminals(server)?;
        let Some(epoch) = server.store.terminal_epoch_if_allowed() else {
            return self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端未允许远程终端"),
            );
        };
        if self.terminals.contains_key(&id) {
            return Ok(());
        }
        let Some(permit) = server.try_acquire_terminal_slot() else {
            return self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端终端仍在使用或关闭，请稍后重试"),
            );
        };
        let store = server.store.clone();
        let allowed = move || store.terminal_epoch_if_allowed() == Some(epoch);
        let tx = self.terminal_events_tx.clone();
        match TerminalWorker::start(request, epoch, permit, allowed, move |event| {
            let _ = tx.try_send((id, event));
        }) {
            Ok(worker) => {
                self.terminals.insert(id, worker);
                Ok(())
            }
            Err(_) => self.send_terminal_status(
                id,
                TerminalStatusKind::Rejected,
                Some("电脑端终端启动失败"),
            ),
        }
    }

    fn submit_terminal(
        &mut self,
        server: &HostServer,
        id: u32,
        command: TerminalCommand,
    ) -> Result<()> {
        let epoch = server.store.terminal_epoch_if_allowed();
        if let Some(worker) = self.terminals.get(&id) {
            if Some(worker.epoch) == epoch && !worker.submit(command) {
                self.send_terminal_status(
                    id,
                    TerminalStatusKind::Busy,
                    Some("终端正在处理输入，请稍后重试"),
                )?;
            }
        }
        Ok(())
    }

    fn reap_terminals(&mut self, server: &HostServer) -> Result<()> {
        let epoch = server.store.terminal_epoch_if_allowed();
        let mut closed_ids = Vec::new();
        self.terminals.retain(|id, worker| {
            if Some(worker.epoch) != epoch {
                closed_ids.push(*id);
                false
            } else {
                worker.completion.has_changed().is_ok()
            }
        });
        for id in closed_ids {
            self.send_terminal_status(
                id,
                TerminalStatusKind::Closed,
                Some("电脑端已撤回远程终端权限"),
            )?;
        }
        Ok(())
    }

    fn send_terminal_status(
        &mut self,
        term_id: u32,
        state: TerminalStatusKind,
        message: Option<&str>,
    ) -> Result<()> {
        self.send_typed_control(
            "terminal_status",
            &TerminalStatusMsg {
                term_id,
                state,
                message: message.map(str::to_owned),
            },
        )
    }

    fn send_mic_report(&mut self, report: MicUplinkReport) -> Result<()> {
        match report {
            MicUplinkReport::Status(status) => self.send_typed_control("mic_status", &status),
            MicUplinkReport::LegacyNotice { code, message } => self.send_notice(&code, &message),
        }
    }

    fn send_notice(&mut self, code: &str, message: &str) -> Result<()> {
        self.send_control(json!({"type": "notice", "code": code, "message": message}))
    }

    fn maybe_send_host_state(&mut self, server: &HostServer, force: bool) -> Result<()> {
        let state = server.build_host_state_sync();
        if !state.mic_passthrough {
            if let Some(report) = self.mic_uplink.disable_if_active() {
                self.send_mic_report(report)?;
            }
        }
        let encoded = serde_json::to_vec(&state)?;
        if !force && self.last_host_state_json.as_ref() == Some(&encoded) {
            return Ok(());
        }
        self.last_host_state_json = Some(encoded);
        self.send_typed_control("host_state", &state)
    }

    fn send_typed_control<T: Serialize>(&mut self, msg_type: &str, payload: &T) -> Result<()> {
        let mut value = serde_json::to_value(payload)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("type".into(), json!(msg_type));
        }
        self.send_control(value)
    }

    fn cleanup_resources(&mut self, server: &HostServer) -> bool {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| self.cleanup_resources_blocking(server))
            }
            _ => self.cleanup_resources_blocking(server),
        }
    }

    fn cleanup_resources_blocking(&mut self, server: &HostServer) -> bool {
        if self.cleaned {
            return true;
        }
        self.cleaned = true;
        self.clip_stop.store(true, Ordering::Release);
        self.file_download = None;
        self.file_manager = FileTransferManager::new();
        self.terminals.clear();
        self.mic_uplink.renderer.take();
        if let Some(mut worker) = self.capture.take() {
            worker.stop_and_join();
        }
        disable_privacy_curtain();
        let output_restored = lumadesk_audio::mute::restore_original_audio_endpoint();
        let mic_restored = lumadesk_audio::mute::restore_original_mic_endpoint();
        if server.store.state().settings.lock_on_disconnect {
            let _ = lock_workstation();
        }
        output_restored && mic_restored
    }

    fn flush_outbound_control(&mut self) -> Result<()> {
        while let Some(message) = self.outbound_control.pop_front() {
            self.wire
                .queue_reliable(control_stream(&message), &serde_json::to_vec(&message)?);
        }
        Ok(())
    }

    fn send_control(&mut self, value: Value) -> Result<()> {
        if value["type"] == "file_chunk_ack" {
            if let Some(pending) = self.outbound_control.iter_mut().rev().find(|pending| {
                pending["type"] == "file_chunk_ack" && pending["transfer_id"] == value["transfer_id"]
            }) {
                *pending = value;
                return Ok(());
            }
        }
        if self.outbound_control.len() >= 512 {
            anyhow::bail!("控制通道缓冲区已满");
        }
        self.outbound_control.push_back(value);
        Ok(())
    }

    fn input(&self, events: Vec<InputEvent>) {
        if events.len() <= 64 {
            self.capture_command(CaptureCommand::Input(events));
        }
    }

    pub fn attach_host_disconnect(&mut self, rx: tokio::sync::oneshot::Receiver<()>) {
        self.host_disconnect_rx = Some(rx);
    }

    pub fn capture_command_sender(
        &self,
    ) -> Option<tokio::sync::mpsc::Sender<CaptureCommand>> {
        self.capture.as_ref().map(|c| c.command_sender())
    }

    fn capture_command(&self, command: CaptureCommand) {
        if let Some(capture) = &self.capture {
            capture.command(command);
        }
    }

    fn update_bitrate(&self) {
        let rate = self.effective_bitrate.clamp(500, 50_000);
        self.capture_command(CaptureCommand::Bitrate(rate));
        if let Some(pacer) = &self.pacer_tx {
            let pacer_rate = pacer_rate_kbps(self.current_route, rate);
            let bulk = if self.mode == StreamMode::Headless {
                pacer_rate
            } else {
                (rate / 4).max(250).min(pacer_rate)
            };
            pacer.set_limits(self.current_route.mtu(), pacer_rate, bulk);
        }
    }

    fn maybe_adapt_bitrate(&mut self, report: &V5Telemetry, now: Instant) {
        let rfi_delta = report.rfi_sent.saturating_sub(self.last_rfi_sent);
        self.last_rfi_sent = report.rfi_sent;
        if self.current_route == Route::Lan {
            self.consecutive_rfi_periods = 0;
            if self.effective_bitrate != self.bitrate_limit {
                self.effective_bitrate = self.bitrate_limit.clamp(500, 50_000);
                self.update_bitrate();
                self.last_aimd_adjust = now;
            }
            return;
        }
        if rfi_delta > 0 {
            self.consecutive_rfi_periods = self.consecutive_rfi_periods.saturating_add(1);
        } else {
            self.consecutive_rfi_periods = 0;
        }
        let loss_pct = report.loss_pct.unwrap_or(0.0);
        let min_interval = if loss_pct >= 4.0 || self.consecutive_rfi_periods >= 2 {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(1_500)
        };
        if now.duration_since(self.last_aimd_adjust) < min_interval {
            return;
        }
        let next = compute_aimd_bitrate(
            self.effective_bitrate,
            self.bitrate_limit,
            loss_pct,
            self.consecutive_rfi_periods,
        );
        if next != self.effective_bitrate {
            self.effective_bitrate = next;
            self.last_aimd_adjust = now;
            self.update_bitrate();
        }
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        let server = self.server.clone();
        self.cleanup_resources(&server);
    }
}

fn deserialize_hwnd_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => "0".to_string(),
    })
}

fn control_stream(message: &Value) -> ReliableStream {
    match message
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "image_clipboard" | "thumbnail" | "thumbnail_req" | "thumbnail_resp" => {
            ReliableStream::Bulk
        }
        other if other.starts_with("file_") => ReliableStream::Bulk,
        _ => ReliableStream::Control,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_window_and_game_ime_accept_all_client_shapes() {
        let win_null: Control = serde_json::from_str(r#"{"type":"window","hwnd":null}"#).unwrap();
        assert!(matches!(win_null, Control::Window { ref hwnd } if hwnd == "0"));

        let win_num: Control = serde_json::from_str(r#"{"type":"window","hwnd":12345}"#).unwrap();
        assert!(matches!(win_num, Control::Window { ref hwnd } if hwnd == "12345"));

        let ime_unit: Control = serde_json::from_str(r#"{"type":"game_ime_english"}"#).unwrap();
        assert!(matches!(ime_unit, Control::GameImeEnglish { enabled: None }));

        let ime_flag: Control =
            serde_json::from_str(r#"{"type":"game_ime_english","enabled":true}"#).unwrap();
        assert!(matches!(
            ime_flag,
            Control::GameImeEnglish {
                enabled: Some(true)
            }
        ));

        let thumb_plain: Control = serde_json::from_str(r#"{"type":"thumbnail_req"}"#).unwrap();
        assert!(matches!(thumb_plain, Control::ThumbnailReq { hwnd: None }));
        let thumb_win: Control =
            serde_json::from_str(r#"{"type":"thumbnail_req","hwnd":"98765"}"#).unwrap();
        assert!(matches!(
            thumb_win,
            Control::ThumbnailReq { hwnd: Some(ref h) } if h == "98765"
        ));
    }

    #[test]
    fn v5_0_3_aimd_bitrate_pacer_headroom_and_quality_partial_payload() {
        // LAN gets >= 3x headroom (at least 150 Mbps); WAN/Relay gets 1.5x headroom capped at 60 Mbps
        assert_eq!(pacer_rate_kbps(Route::Lan, 20_000), 150_000);
        assert_eq!(pacer_rate_kbps(Route::Wan, 10_000), 15_000);
        assert_eq!(pacer_rate_kbps(Route::Wan, 4_000), 8_000);
        assert_eq!(pacer_rate_kbps(Route::Relay, 45_000), 60_000);

        // Single-period transient RFI (<4% loss) does NOT slash bitrate
        assert_eq!(compute_aimd_bitrate(20_000, 30_000, 0.0, 1), 20_000);
        // Sustained congestion (loss >= 4% or >=2 consecutive RFI periods) cuts gently by 0.8x, floored at min(limit, 2500)
        assert_eq!(compute_aimd_bitrate(20_000, 30_000, 4.0, 0), 16_000);
        assert_eq!(compute_aimd_bitrate(20_000, 30_000, 0.0, 2), 16_000);
        assert_eq!(compute_aimd_bitrate(2_700, 10_000, 5.0, 2), 2_500);
        assert_eq!(compute_aimd_bitrate(1_500, 1_500, 5.0, 2), 1_500);

        // Zero loss ramps additively up toward user limit and never exceeds limit
        let ramped = compute_aimd_bitrate(12_000, 20_000, 0.0, 0);
        assert!(ramped > 12_000 && ramped <= 20_000);
        assert_eq!(compute_aimd_bitrate(19_500, 20_000, 0.0, 0), 20_000);

        // Live Pacer limit update stays lock-free and updates atomically
        let pacer = strata_core::v5::pacer::Pacer::spawn(1160, 10_000, 2_000, |_| Ok(())).unwrap();
        pacer.sender().set_limits(1360, 25_000, 4_000);

        // Partial & preset Quality control payloads deserialize with optional bitrate/resolution
        let partial_q: Control =
            serde_json::from_str(r#"{"type":"quality","fps":120,"yuv444":false}"#).unwrap();
        assert!(matches!(
            partial_q,
            Control::Quality {
                bitrate_kbps: None,
                fps: Some(120),
                yuv444: Some(false),
                ..
            }
        ));
        let full_q: Control = serde_json::from_str(
            r#"{"type":"quality","width":1280,"height":720,"fps":30,"bitrate_kbps":4000,"codec":"hevc","yuv444":false,"hdr10":false,"full_range":true}"#,
        )
        .unwrap();
        assert!(matches!(
            full_q,
            Control::Quality {
                bitrate_kbps: Some(4000),
                width: Some(1280),
                height: Some(720),
                fps: Some(30),
                ..
            }
        ));
    }
}
