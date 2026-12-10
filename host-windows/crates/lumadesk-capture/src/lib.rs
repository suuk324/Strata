pub mod cursor;
mod windows_capture;
pub use windows_capture::{capture_window_exists, enumerate_capture_windows, supports_window_capture};
use windows_capture::{describe_window, window_handle, window_rect};
pub use cursor::{CursorShapeData, CursorStateUpdate};

use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::control::DisplayInfo;
use tracing::{debug, info, warn};
use windows::core::{Interface, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::SizeInt32;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
pub use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplaySettingsW, GetDC, GetDIBits, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS, ENUM_CURRENT_SETTINGS,
    MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    DF_ALLOWOTHERACCOUNTHOOK,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

static DPI_INIT: Once = Once::new();

pub fn ensure_dpi_aware() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

fn try_attach_input_desktop() {
    unsafe {
        if let Ok(desk) = OpenInputDesktop(DF_ALLOWOTHERACCOUNTHOOK, false, DESKTOP_ACCESS_FLAGS(0x01FF)) {
            let _ = SetThreadDesktop(desk);
            let _ = CloseDesktop(desk);
        }
    }
}

#[derive(Debug, Clone)]
pub struct DisplayTarget {
    pub info: DisplayInfo,
    pub adapter_index: u32,
    pub output_index: u32,
    pub adapter_name: String,
    pub desktop_hdr_enabled: Option<bool>,
    pub rect: RECT,
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn query_refresh_hz(device_name: &[u16]) -> u32 {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(PCWSTR(device_name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
            .as_bool()
            && dm.dmDisplayFrequency > 0
        {
            return dm.dmDisplayFrequency;
        }
    }
    60
}

/// Enumerates all active attached desktop displays in a purely read-only way.
/// Never modifies display topology or enables/disables monitors.
pub fn enumerate_displays() -> Result<Vec<DisplayTarget>> {
    ensure_dpi_aware();
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().context("CreateDXGIFactory1 failed")?;
        let mut results = Vec::new();
        let mut adapter_idx = 0u32;

        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_idx) {
                Ok(a) => a,
                Err(_) => break,
            };
            let adapter_desc = adapter.GetDesc1()?;
            let adapter_name = wide_to_string(&adapter_desc.Description);

            let mut output_idx = 0u32;
            loop {
                let output = match adapter.EnumOutputs(output_idx) {
                    Ok(o) => o,
                    Err(_) => break,
                };
                let desc = output.GetDesc()?;
                if desc.AttachedToDesktop.as_bool() {
                    let rect = desc.DesktopCoordinates;
                    let width = (rect.right - rect.left).max(0) as u32;
                    let height = (rect.bottom - rect.top).max(0) as u32;
                    if width > 0 && height > 0 {
                        let refresh_hz = query_refresh_hz(&desc.DeviceName);
                        let primary = rect.left == 0 && rect.top == 0;
                        let name = format!(
                            "显示器 {} ({}x{} @{}Hz)",
                            results.len() + 1,
                            width,
                            height,
                            refresh_hz
                        );
                        let index = results.len() as u32;
                        results.push(DisplayTarget {
                            info: DisplayInfo {
                                index,
                                name,
                                width,
                                height,
                                refresh_hz,
                                primary,
                            },
                            adapter_index: adapter_idx,
                            output_index: output_idx,
                            adapter_name: adapter_name.clone(),
                            desktop_hdr_enabled: output_hdr_enabled(&output),
                            rect,
                        });
                    }
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }

        results.sort_by_key(|d| (!d.info.primary, d.info.index));
        for (i, d) in results.iter_mut().enumerate() {
            d.info.index = i as u32;
            d.info.name = format!(
                "显示器 {}{} ({}x{} @{}Hz)",
                i + 1,
                if d.info.primary { " · 主屏" } else { "" },
                d.info.width,
                d.info.height,
                d.info.refresh_hz
            );
        }

        Ok(results)
    }
}

pub fn detect_best_gpu_name() -> String {
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut names = Vec::new();
            let mut i = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                if let Ok(desc) = adapter.GetDesc1() {
                    let name = wide_to_string(&desc.Description);
                    if !name.contains("Basic Render") && !name.contains("Virtual") {
                        names.push(name);
                    }
                }
                i += 1;
            }
            if let Some(nv) = names.iter().find(|n| n.to_uppercase().contains("NVIDIA")) {
                return nv.clone();
            }
            if let Some(first) = names.first() {
                return first.clone();
            }
        }
    }
    "Windows GPU".to_string()
}

pub enum CaptureResult {
    Frame(ID3D11Texture2D),
    Timeout,
    DeviceLost,
}

enum CaptureBackend {
    Dxgi(IDXGIOutputDuplication),
    Wgc(WgcBackend),
    Gdi(GdiBackend),
}

struct WgcBackend {
    frame_pool: Direct3D11CaptureFramePool,
    _session: GraphicsCaptureSession,
    _item: GraphicsCaptureItem,
    frame_ready: Arc<(Mutex<bool>, Condvar)>,
    window_size: Option<SizeInt32>,
    content_size: SizeInt32,
}

impl WgcBackend {
    fn new(device: &ID3D11Device, rect: RECT, window: Option<HWND>, capture_cursor_in_frame: bool) -> Result<Self> {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            let interop: IGraphicsCaptureItemInterop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .context("IGraphicsCaptureItemInterop factory failed")?;
            let item: GraphicsCaptureItem = if let Some(hwnd) = window {
                interop.CreateForWindow(hwnd).context("WGC CreateForWindow failed")?
            } else {
                let pt = POINT { x: rect.left + (rect.right - rect.left) / 2, y: rect.top + (rect.bottom - rect.top) / 2 };
                let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
                if hmon.is_invalid() {
                    return Err(anyhow!("MonitorFromPoint failed"));
                }
                interop.CreateForMonitor(hmon).context("WGC CreateForMonitor failed")?
            };

            let dxgi_device: IDXGIDevice = device.cast()?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
            let d3d_device: IDirect3DDevice = inspectable.cast()?;

            let size = item.Size()?;
            anyhow::ensure!(size.Width > 0 && size.Height > 0, "WGC item has no visible area");
            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;

            let frame_ready = Arc::new((Mutex::new(false), Condvar::new()));
            let ready_clone = frame_ready.clone();
            frame_pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                let (lock, cv) = &*ready_clone;
                if let Ok(mut g) = lock.lock() {
                    *g = true;
                    cv.notify_one();
                }
                Ok(())
            }))?;

            let session = frame_pool.CreateCaptureSession(&item)?;
            // Disable yellow capture border on Windows 11 when supported; hide baked cursor when hardware cursor is active
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(capture_cursor_in_frame);
            session.StartCapture()?;

            Ok(Self {
                frame_pool,
                _session: session,
                _item: item,
                frame_ready,
                window_size: window.map(|_| size),
                content_size: size,
            })
        }
    }

    fn acquire_into(
        &self,
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        timeout_ms: u32,
    ) -> Result<CaptureResult> {
        // Wait briefly for next frame event if none already queued
        if let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            return self.copy_wgc_frame(context, dst, frame);
        }

        let (lock, cv) = &*self.frame_ready;
        {
            let guard = lock.lock().unwrap();
            let (mut g, _) = cv
                .wait_timeout(guard, Duration::from_millis(timeout_ms as u64))
                .unwrap();
            *g = false;
        }

        if let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            return self.copy_wgc_frame(context, dst, frame);
        }
        Ok(CaptureResult::Timeout)
    }

    fn copy_wgc_frame(
        &self,
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        frame: windows::Graphics::Capture::Direct3D11CaptureFrame,
    ) -> Result<CaptureResult> {
        let size = frame.ContentSize()?;
        if size.Width != self.content_size.Width || size.Height != self.content_size.Height {
            let _ = frame.Close();
            return Ok(if size.Width > 0 && size.Height > 0 {
                CaptureResult::DeviceLost
            } else {
                CaptureResult::Timeout
            });
        }
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
        unsafe {
            context.CopyResource(dst, &src_tex);
        }
        let _ = frame.Close();
        Ok(CaptureResult::Frame(dst.clone()))
    }
}

struct GdiBackend {
    rect: RECT,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl GdiBackend {
    fn new(rect: RECT, width: u32, height: u32) -> Self {
        Self {
            rect,
            width,
            height,
            pixels: vec![0u8; (width * height * 4) as usize],
        }
    }

    fn capture_into(&mut self, context: &ID3D11DeviceContext, dst: &ID3D11Texture2D) -> Result<bool> {
        unsafe {
            let hdc_screen = GetDC(HWND::default());
            if hdc_screen.is_invalid() {
                return Ok(false);
            }
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, self.width as i32, self.height as i32);
            let old = SelectObject(hdc_mem, hbm);

            let ok = BitBlt(
                hdc_mem,
                0,
                0,
                self.width as i32,
                self.height as i32,
                hdc_screen,
                self.rect.left,
                self.rect.top,
                SRCCOPY,
            )
            .is_ok();

            if ok {
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: self.width as i32,
                        biHeight: -(self.height as i32), // top-down BGRA
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    self.height,
                    Some(self.pixels.as_mut_ptr() as *mut _),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                context.UpdateSubresource(
                    dst,
                    0,
                    None,
                    self.pixels.as_ptr() as *const _,
                    self.width * 4,
                    0,
                );
            }

            SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(HWND::default(), hdc_screen);
            Ok(ok)
        }
    }
}

pub struct ScreenCapturer {
    pub target: DisplayTarget,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub backend_name: &'static str,
    prefer_fp16: bool,
    backend: CaptureBackend,
    frame_texture: ID3D11Texture2D,
    staging_texture: Option<ID3D11Texture2D>,
    has_frame: bool,
    pointer_shape_buf: Vec<u8>,
    last_cursor_shape_id: u32,
    last_cursor_hotspot: (i32, i32),
    last_cursor_pos: (i32, i32),
    last_cursor_visible: bool,
    pending_cursor_update: Option<CursorStateUpdate>,
}

/// Normalizes a DXGI cursor hotspot position (`pos + hotspot`) onto `[0, 65535]` over `(mon_w, mon_h)`.
pub fn normalize_cursor_hotspot(
    pos_x: i32,
    pos_y: i32,
    hotspot_x: i32,
    hotspot_y: i32,
    mon_w: u32,
    mon_h: u32,
) -> (u16, u16) {
    let denom_w = mon_w.saturating_sub(1).max(1) as f64;
    let denom_h = mon_h.saturating_sub(1).max(1) as f64;
    let hx = (pos_x + hotspot_x) as f64;
    let hy = (pos_y + hotspot_y) as f64;
    let x_norm = ((hx / denom_w) * 65535.0).round().clamp(0.0, 65535.0) as u16;
    let y_norm = ((hy / denom_h) * 65535.0).round().clamp(0.0, 65535.0) as u16;
    (x_norm, y_norm)
}

fn output_hdr_enabled(output: &IDXGIOutput) -> Option<bool> {
    unsafe {
        output.cast::<IDXGIOutput6>().ok()
            .and_then(|output| output.GetDesc1().ok())
            .map(|desc| desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
    }
}

unsafe fn duplicate_output_for(
    device: &ID3D11Device,
    output: &IDXGIOutput,
    prefer_fp16: bool,
) -> Result<IDXGIOutputDuplication> {
    let hdr_output = prefer_fp16 && output_hdr_enabled(output) == Some(true);
    if let Ok(out5) = output.cast::<IDXGIOutput5>() {
        let dup_res = if hdr_output {
            let fmts = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
            out5.DuplicateOutput1(device, 0, &fmts)
        } else {
            let fmts = [DXGI_FORMAT_B8G8R8A8_UNORM];
            out5.DuplicateOutput1(device, 0, &fmts)
        };
        if let Ok(dup) = dup_res {
            return Ok(dup);
        }
    }
    let out1: IDXGIOutput1 = output.cast()?;
    out1.DuplicateOutput(device)
        .context("DXGI DuplicateOutput failed")
}

impl ScreenCapturer {
    pub fn new(display_index: u32) -> Result<Self> {
        Self::new_with_options(display_index, false, true)
    }

    pub fn new_with_hdr(display_index: u32, prefer_fp16: bool) -> Result<Self> {
        Self::new_with_options(display_index, prefer_fp16, true)
    }

    pub fn new_with_options(
        display_index: u32,
        prefer_fp16: bool,
        hardware_cursor: bool,
    ) -> Result<Self> {
        Self::new_with_source(display_index, prefer_fp16, hardware_cursor, None)
    }

    pub fn new_for_window(display_index: u32, hwnd: u64) -> Result<Self> {
        let hwnd = window_handle(hwnd).context("invalid window handle")?;
        Self::new_with_source(display_index, false, false, Some(hwnd))
    }

    fn new_with_source(
        display_index: u32,
        prefer_fp16: bool,
        _hardware_cursor: bool,
        window: Option<HWND>,
    ) -> Result<Self> {
        ensure_dpi_aware();
        try_attach_input_desktop();

        let displays = enumerate_displays()?;
        let window_target = window.map(|hwnd| describe_window(hwnd).context("window is no longer visible")).transpose()?;
        let mut target = window_target.as_ref()
            .and_then(|(_, rect)| {
                let x = rect.left + (rect.right - rect.left) / 2;
                let y = rect.top + (rect.bottom - rect.top) / 2;
                displays.iter().find(|display| display.rect.left <= x && x < display.rect.right
                    && display.rect.top <= y && y < display.rect.bottom)
            })
            .or_else(|| displays.iter().find(|display| display.info.index == display_index))
            .or_else(|| displays.first())
            .context("no active displays found")?
            .clone();
        if let Some((title, rect)) = window_target {
            target.info.name = title;
            target.rect = rect;
        }

        info!(
            "Initializing capturer on {} ({}x{} @{}Hz, adapter: {})",
            target.info.name,
            target.info.width,
            target.info.height,
            target.info.refresh_hz,
            target.adapter_name
        );

        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapters1(target.adapter_index)?;
            let output = adapter.EnumOutputs(target.output_index)?;

            let mut device = None;
            let mut context = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            let res = D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            );
            if res.is_err() {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .context("D3D11CreateDevice failed")?;
            }

            let device = device.ok_or_else(|| anyhow!("D3D11 device missing"))?;
            let context = context.ok_or_else(|| anyhow!("D3D11 context missing"))?;

            let window_backend = window.map(|hwnd| WgcBackend::new(&device, target.rect, Some(hwnd), true)).transpose()?;
            if let Some(size) = window_backend.as_ref().and_then(|backend| backend.window_size) {
                target.info.width = size.Width as u32;
                target.info.height = size.Height as u32;
                target.rect.right = target.rect.left + size.Width;
                target.rect.bottom = target.rect.top + size.Height;
            }

            let desc = D3D11_TEXTURE2D_DESC {
                Width: target.info.width,
                Height: target.info.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut frame_texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut frame_texture))?;
            let frame_texture = frame_texture.unwrap();

            // Tier 1: DXGI DuplicateOutput1 (FP16 HDR-safe when prefer_fp16=true) / DuplicateOutput
            let (backend, backend_name) = if let Some(wgc) = window_backend {
                (CaptureBackend::Wgc(wgc), "WGC window")
            } else {
                let dxgi_try: Result<IDXGIOutputDuplication> =
                    duplicate_output_for(&device, &output, prefer_fp16);

                match dxgi_try {
                    Ok(dup) => {
                        info!("Capture backend: DXGI Desktop Duplication");
                        (CaptureBackend::Dxgi(dup), "DXGI")
                    }
                    Err(dxgi_err) => {
                        warn!("DXGI Desktop Duplication unavailable ({dxgi_err}), trying Windows.Graphics.Capture (WGC)...");
                        match WgcBackend::new(&device, target.rect, None, true) {
                            Ok(wgc) => {
                                info!("Capture backend: Windows.Graphics.Capture (WGC GPU)");
                                (CaptureBackend::Wgc(wgc), "WGC")
                            }
                            Err(wgc_err) => {
                                warn!("WGC unavailable ({wgc_err}), using GDI GPU-upload fallback");
                                (
                                    CaptureBackend::Gdi(GdiBackend::new(
                                        target.rect,
                                        target.info.width,
                                        target.info.height,
                                    )),
                                    "GDI",
                                )
                            }
                        }
                    }
                }
            };

            Ok(Self {
                target,
                device,
                context,
                backend_name,
                prefer_fp16,
                backend,
                frame_texture,
                staging_texture: None,
                has_frame: false,
                pointer_shape_buf: Vec::new(),
                last_cursor_shape_id: 0,
                last_cursor_hotspot: (0, 0),
                last_cursor_pos: (0, 0),
                last_cursor_visible: false,
                pending_cursor_update: None,
            })
        }
    }

    pub fn current_window_rect(&self, hwnd: u64) -> Option<RECT> {
        let mut rect = window_rect(window_handle(hwnd)?)?;
        rect.right = rect.left + self.target.info.width as i32;
        rect.bottom = rect.top + self.target.info.height as i32;
        Some(rect)
    }

    /// True native physical monitor dimensions (independent of encoder downscale).
    pub fn native_size(&self) -> (u32, u32) {
        (self.target.info.width, self.target.info.height)
    }

    pub fn is_using_dxgi(&self) -> bool {
        matches!(self.backend, CaptureBackend::Dxgi(_))
    }

    /// Probes DXGI Desktop Duplication recovery when running on a WGC/GDI monitor fallback
    /// (for example after Lock Screen / UAC / Sleep recovery).
    pub fn try_recover_dxgi(&mut self, prefer_fp16: bool) -> bool {
        if self.is_using_dxgi() || self.backend_name == "WGC window" {
            return false;
        }
        unsafe {
            try_attach_input_desktop();
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return false;
            };
            let Ok(adapter) = factory.EnumAdapters1(self.target.adapter_index) else {
                return false;
            };
            let Ok(output) = adapter.EnumOutputs(self.target.output_index) else {
                return false;
            };
            let Ok(desc) = output.GetDesc() else {
                return false;
            };
            let Ok(dup) = duplicate_output_for(&self.device, &output, prefer_fp16) else {
                return false;
            };

            let new_w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(1) as u32;
            let new_h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(1) as u32;
            let resolution_changed =
                new_w != self.target.info.width || new_h != self.target.info.height;
            self.target.rect = desc.DesktopCoordinates;
            if resolution_changed {
                self.target.info.width = new_w;
                self.target.info.height = new_h;
                let tex_desc = D3D11_TEXTURE2D_DESC {
                    Width: new_w,
                    Height: new_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut new_tex = None;
                if self.device.CreateTexture2D(&tex_desc, None, Some(&mut new_tex)).is_ok() {
                    if let Some(tex) = new_tex {
                        self.frame_texture = tex;
                    }
                }
            }
            self.prefer_fp16 = prefer_fp16;
            self.has_frame = false;
            self.last_cursor_shape_id = 0;
            self.last_cursor_visible = false;
            self.pending_cursor_update = None;
            self.backend = CaptureBackend::Dxgi(dup);
            self.backend_name = "DXGI";
            info!(
                "Recovered DXGI Desktop Duplication after fallback ({}x{}, resolution_changed={})",
                self.target.info.width, self.target.info.height, resolution_changed
            );
            true
        }
    }

    fn recreate_dxgi(&mut self) -> Result<bool> {
        unsafe {
            try_attach_input_desktop();
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapters1(self.target.adapter_index)?;
            let output = adapter.EnumOutputs(self.target.output_index)?;
            let desc = output.GetDesc()?;
            let new_w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(1) as u32;
            let new_h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(1) as u32;
            let resolution_changed = new_w != self.target.info.width || new_h != self.target.info.height;
            let old = self.target.rect;
            let current = desc.DesktopCoordinates;
            let position_changed = old.left != current.left || old.top != current.top;
            self.target.rect = current;
            if resolution_changed {
                self.target.info.width = new_w;
                self.target.info.height = new_h;
                let tex_desc = D3D11_TEXTURE2D_DESC {
                    Width: new_w,
                    Height: new_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut new_tex = None;
                self.device.CreateTexture2D(&tex_desc, None, Some(&mut new_tex))?;
                self.frame_texture = new_tex.ok_or_else(|| anyhow!("CreateTexture2D failed on resize"))?;
                self.has_frame = false;
            }
            // DXGI permits only one duplication of an output per process.
            self.backend = CaptureBackend::Gdi(GdiBackend::new(
                self.target.rect,
                self.target.info.width,
                self.target.info.height,
            ));
            self.has_frame = false;
            let dup = duplicate_output_for(&self.device, &output, self.prefer_fp16)?;
            self.backend = CaptureBackend::Dxgi(dup);
            Ok(resolution_changed || position_changed)
        }
    }

    unsafe fn ensure_texture_matches(
        device: &ID3D11Device,
        frame_texture: &mut ID3D11Texture2D,
        src_tex: &ID3D11Texture2D,
    ) -> Result<()> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        src_tex.GetDesc(&mut src_desc);
        let mut cur_desc = D3D11_TEXTURE2D_DESC::default();
        frame_texture.GetDesc(&mut cur_desc);
        if src_desc.Format != cur_desc.Format
            || src_desc.Width != cur_desc.Width
            || src_desc.Height != cur_desc.Height
        {
            let new_desc = D3D11_TEXTURE2D_DESC {
                Width: src_desc.Width,
                Height: src_desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32
                    | D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut new_tex = None;
            device.CreateTexture2D(&new_desc, None, Some(&mut new_tex))?;
            *frame_texture =
                new_tex.ok_or_else(|| anyhow!("CreateTexture2D failed on format change"))?;
        }
        Ok(())
    }

    /// Returns the latest hardware cursor position/shape update if the cursor moved or changed.
    pub fn take_cursor_update(&mut self) -> Option<CursorStateUpdate> {
        self.pending_cursor_update.take()
    }

    /// Captures the next desktop frame on GPU and extracts hardware cursor metadata.
    pub fn capture_frame(&mut self, timeout_ms: u32) -> Result<CaptureResult> {
        let mon_w = self.target.info.width;
        let mon_h = self.target.info.height;

        match &mut self.backend {
            CaptureBackend::Dxgi(duplication) => unsafe {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;

                match duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                    Ok(()) => {
                        // Extract hardware cursor shape & position before ReleaseFrame()
                        let mut shape_changed: Option<CursorShapeData> = None;
                        if info.PointerShapeBufferSize > 0 {
                            let need = info.PointerShapeBufferSize as usize;
                            if self.pointer_shape_buf.len() < need {
                                self.pointer_shape_buf.resize(need, 0);
                            }
                            let mut req_size = 0u32;
                            let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                            if duplication
                                .GetFramePointerShape(
                                    self.pointer_shape_buf.len() as u32,
                                    self.pointer_shape_buf.as_mut_ptr().cast(),
                                    &mut req_size,
                                    &mut shape_info,
                                )
                                .is_ok()
                            {
                                if let Some(shape) = cursor::convert_dxgi_pointer_shape(
                                    &self.pointer_shape_buf[..req_size as usize],
                                    &shape_info,
                                ) {
                                    self.last_cursor_hotspot =
                                        (shape.hotspot_x as i32, shape.hotspot_y as i32);
                                    if shape.shape_id != self.last_cursor_shape_id {
                                        self.last_cursor_shape_id = shape.shape_id;
                                        shape_changed = Some(shape);
                                    }
                                }
                            }
                        }

                        // DXGI spec: PointerPosition is only valid when LastMouseUpdateTime != 0.
                        if info.LastMouseUpdateTime != 0 {
                            self.last_cursor_visible = info.PointerPosition.Visible.as_bool();
                            self.last_cursor_pos = (
                                info.PointerPosition.Position.x,
                                info.PointerPosition.Position.y,
                            );
                        }

                        if info.LastMouseUpdateTime != 0 || shape_changed.is_some() {
                            let (x_norm, y_norm) = normalize_cursor_hotspot(
                                self.last_cursor_pos.0,
                                self.last_cursor_pos.1,
                                self.last_cursor_hotspot.0,
                                self.last_cursor_hotspot.1,
                                mon_w,
                                mon_h,
                            );
                            let shape_changed = shape_changed.or_else(|| {
                                self.pending_cursor_update
                                    .as_mut()
                                    .and_then(|pending| pending.shape_changed.take())
                            });
                            self.pending_cursor_update = Some(CursorStateUpdate {
                                visible: self.last_cursor_visible,
                                x_norm,
                                y_norm,
                                shape_id: if self.last_cursor_visible {
                                    self.last_cursor_shape_id
                                } else {
                                    0
                                },
                                shape_changed,
                            });
                        }

                        let has_desktop_pixels = info.LastPresentTime != 0 || !self.has_frame;
                        let device = &self.device;
                        let context = &self.context;
                        let frame_texture = &mut self.frame_texture;
                        let has_frame = &mut self.has_frame;
                        let copy_res = (|| -> Result<()> {
                            if has_desktop_pixels {
                                if let Some(res) = resource {
                                    let src_tex: ID3D11Texture2D = res.cast()?;
                                    Self::ensure_texture_matches(device, frame_texture, &src_tex)?;
                                    context.CopyResource(&*frame_texture, &src_tex);
                                    *has_frame = true;
                                }
                            }
                            Ok(())
                        })();
                        let _ = duplication.ReleaseFrame();
                        copy_res?;
                        if has_desktop_pixels && self.has_frame {
                            Ok(CaptureResult::Frame(self.frame_texture.clone()))
                        } else {
                            Ok(CaptureResult::Timeout)
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(CaptureResult::Timeout),
                    Err(e)
                        if e.code() == DXGI_ERROR_DEVICE_REMOVED
                            || e.code() == DXGI_ERROR_DEVICE_RESET =>
                    {
                        warn!("GPU device removed/reset ({:?}), signalling full rebuild", e.code());
                        Ok(CaptureResult::DeviceLost)
                    }
                    Err(e)
                        if e.code() == DXGI_ERROR_ACCESS_LOST
                            || e.code() == DXGI_ERROR_INVALID_CALL =>
                    {
                        warn!("DXGI capture access lost ({:?}), recreating...", e.code());
                        std::thread::sleep(Duration::from_millis(40));
                        match self.recreate_dxgi() {
                            Ok(true) => {
                                warn!("Display resolution changed during ACCESS_LOST, rebuilding stream");
                                return Ok(CaptureResult::DeviceLost);
                            }
                            Ok(false) => {}
                            Err(re) => {
                                debug!("DXGI recreation failed: {re}");
                                return Ok(CaptureResult::DeviceLost);
                            }
                        }
                        Ok(CaptureResult::Timeout)
                    }
                    Err(e) => Err(anyhow!("AcquireNextFrame failed: {e}")),
                }
            },
            CaptureBackend::Wgc(wgc) => {
                let frame = wgc.acquire_into(&self.context, &self.frame_texture, timeout_ms)?;
                self.has_frame |= matches!(frame, CaptureResult::Frame(_));
                Ok(frame)
            }
            CaptureBackend::Gdi(gdi) => {
                if gdi.capture_into(&self.context, &self.frame_texture)? {
                    self.has_frame = true;
                    Ok(CaptureResult::Frame(self.frame_texture.clone()))
                } else {
                    Ok(CaptureResult::Timeout)
                }
            }
        }
    }

    pub fn last_frame(&self) -> Option<ID3D11Texture2D> {
        if self.has_frame {
            Some(self.frame_texture.clone())
        } else {
            None
        }
    }

    pub fn has_fp16_frame(&self) -> bool {
        if !self.has_frame {
            return false;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.frame_texture.GetDesc(&mut desc) };
        desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT
    }

    pub fn copy_to_cpu_bgra(
        &mut self,
        tex: &ID3D11Texture2D,
        out: &mut Vec<u8>,
    ) -> Result<(u32, u32)> {
        unsafe {
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut src_desc);
            if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(anyhow!(
                    "CPU BGRA fallback unsupported for surface format {:?}",
                    src_desc.Format
                ));
            }
            let w = src_desc.Width;
            let h = src_desc.Height;

            let need_new = match &self.staging_texture {
                Some(st) => {
                    let mut sd = D3D11_TEXTURE2D_DESC::default();
                    st.GetDesc(&mut sd);
                    sd.Width != w || sd.Height != h
                }
                None => true,
            };
            if need_new {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut st))?;
                self.staging_texture = st;
            }

            let staging = self.staging_texture.as_ref().unwrap();
            self.context.CopyResource(staging, tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            let row_bytes = (w * 4) as usize;
            out.resize(row_bytes * h as usize, 0);
            let src_ptr = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            for y in 0..h as usize {
                let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes);
                out[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src_row);
            }
            self.context.Unmap(staging, 0);
            Ok((w, h))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_displays_finds_primary() {
        let displays = enumerate_displays().unwrap();
        assert!(!displays.is_empty(), "expected at least one active display");
        println!("Found displays: {displays:#?}");
    }

    #[test]
    fn capture_desktop_thumbnail_produces_jpeg() {
        let (jpeg, w, h) = capture_desktop_thumbnail_jpeg(480, 270, 72).unwrap();
        assert!(jpeg.len() > 500, "expected valid JPEG thumbnail bytes");
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "expected JPEG SOI header");
        println!("Captured live desktop thumbnail: {}x{}, {} bytes", w, h, jpeg.len());
    }
}

/// Captures a lightweight 16:9 JPEG thumbnail of the primary desktop for UU-style Device Cards.
/// Purely read-only; tries fast GDI BitBlt first, falling back to GPU DXGI capture if needed.
pub fn capture_desktop_thumbnail_jpeg(
    target_w: u32,
    target_h: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32)> {
    ensure_dpi_aware();
    try_attach_input_desktop();
    let displays = enumerate_displays()?;
    let primary = displays
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no display available for thumbnail"))?;

    let src_w = primary.info.width;
    let src_h = primary.info.height;

    // Try fast GDI BitBlt first
    let bgra_opt: Option<Vec<u8>> = unsafe {
        let hdc_screen = GetDC(HWND::default());
        if hdc_screen.is_invalid() {
            None
        } else {
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, src_w as i32, src_h as i32);
            let old = SelectObject(hdc_mem, hbm);

            let ok = BitBlt(
                hdc_mem,
                0,
                0,
                src_w as i32,
                src_h as i32,
                hdc_screen,
                primary.rect.left,
                primary.rect.top,
                SRCCOPY,
            )
            .is_ok();

            let res = if ok {
                let mut full_bgra = vec![0u8; (src_w * src_h * 4) as usize];
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: src_w as i32,
                        biHeight: -(src_h as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let rows = GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    src_h,
                    Some(full_bgra.as_mut_ptr() as *mut _),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                if rows > 0 { Some(full_bgra) } else { None }
            } else {
                None
            };

            SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(HWND::default(), hdc_screen);
            res
        }
    };

    // Fallback to GPU capturer if GDI returned nothing
    let full_bgra = match bgra_opt {
        Some(v) => v,
        None => {
            let mut cap = ScreenCapturer::new(0)?;
            let mut raw = Vec::new();
            let mut got = false;
            for _ in 0..8 {
                if let CaptureResult::Frame(tex) = cap.capture_frame(120)? {
                    cap.copy_to_cpu_bgra(&tex, &mut raw)?;
                    got = true;
                    break;
                }
            }
            if !got {
                return Err(anyhow!("Unable to capture desktop thumbnail frame"));
            }
            raw
        }
    };

    encode_bgra_thumbnail_jpeg(&full_bgra, src_w, src_h, target_w, target_h, quality)
}

/// Captures a scaled JPEG thumbnail of a single visible window (for mobile window-picker cards).
pub fn capture_window_thumbnail_jpeg(
    hwnd_val: u64,
    target_w: u32,
    target_h: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32)> {
    let mut cap = ScreenCapturer::new_for_window(0, hwnd_val)?;
    let mut raw = Vec::new();
    for _ in 0..6 {
        if let CaptureResult::Frame(tex) = cap.capture_frame(80)? {
            let (src_w, src_h) = cap.copy_to_cpu_bgra(&tex, &mut raw)?;
            if src_w > 0 && src_h > 0 && raw.len() >= (src_w * src_h * 4) as usize {
                return encode_bgra_thumbnail_jpeg(&raw, src_w, src_h, target_w, target_h, quality);
            }
        }
    }
    Err(anyhow!("Unable to capture window thumbnail frame for hwnd {hwnd_val}"))
}

fn encode_bgra_thumbnail_jpeg(
    full_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    target_w: u32,
    target_h: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32)> {
    anyhow::ensure!(
        src_w > 0 && src_h > 0 && full_bgra.len() >= (src_w * src_h * 4) as usize,
        "invalid BGRA frame buffer for thumbnail"
    );
    let dst_w = target_w.max(160);
    let dst_h = target_h.max(90);

    // Crisp bilinear/area downsample BGRA (src_w x src_h) -> RGB (dst_w x dst_h)
    let mut rgb = Vec::with_capacity((dst_w * dst_h * 3) as usize);
    for dy in 0..dst_h {
        let sy0 = ((dy as u64 * src_h as u64) / dst_h as u64) as usize;
        let sy1 = (((dy as u64 + 1) * src_h as u64) / dst_h as u64)
            .max(sy0 as u64 + 1)
            .min(src_h as u64) as usize;
        let sy_mid = ((sy0 + sy1) / 2).min((src_h - 1) as usize);
        for dx in 0..dst_w {
            let sx0 = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
            let sx1 = (((dx as u64 + 1) * src_w as u64) / dst_w as u64)
                .max(sx0 as u64 + 1)
                .min(src_w as u64) as usize;
            let sx_mid = ((sx0 + sx1) / 2).min((src_w - 1) as usize);
            // 2x2 tap box filter for smooth text & wallpaper edges
            let taps = [
                (sx0, sy0),
                (sx_mid, sy0),
                (sx0, sy_mid),
                (sx_mid, sy_mid),
            ];
            let (mut r_sum, mut g_sum, mut b_sum) = (0u32, 0u32, 0u32);
            for (x, y) in taps {
                let off = (y * src_w as usize + x) * 4;
                b_sum += full_bgra[off] as u32;
                g_sum += full_bgra[off + 1] as u32;
                r_sum += full_bgra[off + 2] as u32;
            }
            rgb.push((r_sum >> 2) as u8);
            rgb.push((g_sum >> 2) as u8);
            rgb.push((b_sum >> 2) as u8);
        }
    }

    let mut jpeg = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality);
    enc.encode(&rgb, dst_w, dst_h, image::ExtendedColorType::Rgb8)
        .context("JPEG thumbnail encode failed")?;

    Ok((jpeg, dst_w, dst_h))
}

#[cfg(test)]
mod cursor_hotspot_tests {
    use super::*;

    #[test]
    fn cursor_hotspot_normalization_centers_ibeam_and_clamps_edges() {
        // 1920x1080 screen, I-beam positioned at (952, 532) with hotspot (8, 8) -> exact pixel (960, 540)
        let (x, y) = normalize_cursor_hotspot(952, 532, 8, 8, 1920, 1080);
        assert_eq!(x, ((960.0_f64 / 1919.0) * 65535.0).round() as u16);
        assert_eq!(y, ((540.0_f64 / 1079.0) * 65535.0).round() as u16);

        // Top-left edge with negative bitmap origin (-4, -4) and hotspot (4, 4) -> (0, 0)
        assert_eq!(normalize_cursor_hotspot(-4, -4, 4, 4, 1920, 1080), (0, 0));

        // Bottom-right edge clamped cleanly to 65535
        assert_eq!(
            normalize_cursor_hotspot(1919, 1079, 8, 8, 1920, 1080),
            (65535, 65535)
        );
    }
}
