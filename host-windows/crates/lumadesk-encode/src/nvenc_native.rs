//! Stage 4 Native `nvEncodeAPI64.dll` Zero-Copy D3D11 Hardware Encoder Backend:
//! - True 10-bit P010 HDR10 (HEVC Main10 + BT.2020 SMPTE ST 2084 PQ VUI)
//! - True YUV 4:4:4 (HEVC FREXT / H.264 High 4:4:4 via direct zero-copy ARGB BGRA input!)
//! - Reference Frame Invalidation (RFI) via `nvEncInvalidateRefFrames` for artifact-free packet loss recovery
//! - Safe runtime DLL loading: gracefully returns `None` on Intel/AMD/non-NVIDIA GPUs so MFT fallback works seamlessly.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::media::VideoCodecId;
use tracing::{info, warn};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Multithread, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};

use crate::hdr_conversion::HdrConversion;
use crate::{EncodedFrame, EncoderConfig};

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeNvencCapabilities {
    pub available: i32,
    pub supports_hevc_10bit: i32,
    pub supports_hevc_444: i32,
    pub supports_h264_444: i32,
    pub supports_rfi: i32,
}

impl NativeNvencCapabilities {
    pub fn is_available(&self) -> bool {
        self.available != 0
    }
    pub fn supports_hdr10(&self) -> bool {
        self.available != 0 && self.supports_hevc_10bit != 0
    }
    pub fn supports_yuv444(&self) -> bool {
        self.available != 0 && (self.supports_hevc_444 != 0 || self.supports_h264_444 != 0)
    }
    pub fn supports_rfi(&self) -> bool {
        self.available != 0 && self.supports_rfi != 0
    }
}

#[repr(C)]
struct NvencShimConfig {
    codec: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    full_range: i32,
    hdr10: i32,
    yuv444: i32,
}

#[repr(C)]
struct NvencShimHandle {
    _private: [u8; 0],
}

extern "C" {
    fn nvenc_shim_probe_caps(d3d11_device: *mut c_void, out_caps: *mut NativeNvencCapabilities) -> i32;
    fn nvenc_shim_create(
        d3d11_device: *mut c_void,
        cfg: *const NvencShimConfig,
        out_err_code: *mut i32,
    ) -> *mut NvencShimHandle;
    fn nvenc_shim_encode_d3d11(
        h: *mut NvencShimHandle,
        d3d11_tex: *mut c_void,
        timestamp_us: u64,
        force_idr: i32,
        out_buf: *mut *mut u8,
        out_len: *mut u32,
        out_is_idr: *mut i32,
    ) -> i32;
    fn nvenc_shim_free_buffer(ptr: *mut u8);
    fn nvenc_shim_invalidate_ref_frames(h: *mut NvencShimHandle, invalid_timestamp_us: u64) -> i32;
    fn nvenc_shim_reconfigure_bitrate(
        h: *mut NvencShimHandle,
        bitrate_kbps: u32,
        fps: u32,
    ) -> i32;
    fn nvenc_shim_is_rfi_enabled(h: *const NvencShimHandle) -> i32;
    fn nvenc_shim_destroy(h: *mut NvencShimHandle);
}

static CACHED_CAPS: OnceLock<NativeNvencCapabilities> = OnceLock::new();

/// Returns the PCI Vendor ID of the DXGI adapter backing a D3D11 device (`0x10DE`=NVIDIA, `0x8086`=Intel, `0x1002`=AMD).
pub fn d3d11_device_vendor_id(device: &ID3D11Device) -> Option<u32> {
    unsafe {
        let dxgi_dev: IDXGIDevice = device.cast().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        Some(desc.VendorId)
    }
}

/// Creates a hardware D3D11 device explicitly bound to the NVIDIA DXGI adapter (`VendorId == 0x10DE`),
/// preventing hybrid Optimus laptops from accidentally probing Intel iGPU (Adapter 0).
pub fn create_nvidia_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            if let Ok(desc) = adapter.GetDesc1() {
                if desc.VendorId == 0x10DE {
                    let mut device = None;
                    let mut context = None;
                    let levels = [D3D_FEATURE_LEVEL_11_0];
                    let adapter_base: windows::Win32::Graphics::Dxgi::IDXGIAdapter = adapter.cast()?;
                    D3D11CreateDevice(
                        &adapter_base,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                    return Ok((device.unwrap(), context.unwrap()));
                }
            }
        }
        Err(anyhow!("No NVIDIA DXGI adapter (0x10DE) found"))
    }
}

/// Probes real hardware NVENC capabilities once per process on the NVIDIA DXGI adapter.
/// Guarantees Iron Law ③: `supports_hdr10` and `supports_yuv444` are ONLY true if this GPU actually supports them!
pub fn probe_native_nvenc_capabilities() -> NativeNvencCapabilities {
    *CACHED_CAPS.get_or_init(|| unsafe {
        if crate::probe_nvenc_dll_version().is_none() {
            return NativeNvencCapabilities::default();
        }
        let dev = match create_nvidia_d3d11_device() {
            Ok((d, _)) => d,
            Err(_) => {
                let mut device = None;
                let levels = [D3D_FEATURE_LEVEL_11_0];
                if D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
                .is_err()
                {
                    return NativeNvencCapabilities::default();
                }
                match device {
                    Some(d) => d,
                    None => return NativeNvencCapabilities::default(),
                }
            }
        };
        let mut caps = NativeNvencCapabilities::default();
        let probe_rc = nvenc_shim_probe_caps(dev.as_raw(), &mut caps);
        if probe_rc == 0 {
            info!(
                "Native NVENC caps probed: avail={}, HEVC-10bit={}, HEVC-444={}, H264-444={}, RFI={}",
                caps.available,
                caps.supports_hevc_10bit,
                caps.supports_hevc_444,
                caps.supports_h264_444,
                caps.supports_rfi
            );
            caps
        } else {
            warn!("Native NVENC probe_caps returned rc={probe_rc} (NVENCSTATUS={})", probe_rc - 100);
            NativeNvencCapabilities::default()
        }
    })
}

enum SurfaceConverter {
    Sdr(GpuSurfaceConverter),
    Hdr(HdrConversion),
}

impl SurfaceConverter {
    fn convert(&mut self, texture: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        match self {
            Self::Sdr(converter) => converter.convert(texture),
            Self::Hdr(converter) => converter.convert(texture),
        }
    }
}

/// GPU conversion to NV12 SDR or scaling of BGRA for 4:4:4.
struct GpuSurfaceConverter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    cursor: usize,
}

impl GpuSurfaceConverter {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        out_w: u32,
        out_h: u32,
        target_format: DXGI_FORMAT,
        full_range: bool,
    ) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device
                .cast()
                .context("D3D11Device lacks ID3D11VideoDevice")?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .context("D3D11DeviceContext lacks ID3D11VideoContext")?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: src_w,
                InputHeight: src_h,
                OutputWidth: out_w,
                OutputHeight: out_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            if let Ok(vc1) = context.cast::<ID3D11VideoContext1>() {
                if target_format == DXGI_FORMAT_B8G8R8A8_UNORM {
                    vc1.VideoProcessorSetStreamColorSpace1(
                        &processor,
                        0,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &processor,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                } else {
                    vc1.VideoProcessorSetStreamColorSpace1(
                        &processor,
                        0,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                    let out_cs = if full_range {
                        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
                    } else {
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                    };
                    vc1.VideoProcessorSetOutputColorSpace1(&processor, out_cs);
                }
            }

            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: target_format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV {
                        MipSlice: 0,
                    },
                },
            };

            let mut ring = Vec::with_capacity(4);
            for _ in 0..4 {
                let mut tex = None;
                device.CreateTexture2D(&rt_desc, None, Some(&mut tex))?;
                let tex = tex.unwrap();
                let mut ov = None;
                video_device.CreateVideoProcessorOutputView(
                    &tex,
                    &enumerator,
                    &ov_desc,
                    Some(&mut ov),
                )?;
                ring.push((tex, ov.unwrap()));
            }

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: out_w as i32,
                bottom: out_h as i32,
            };
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                ring,
                cursor: 0,
            })
        }
    }

    fn convert(&mut self, src_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        unsafe {

            let slot = self.cursor;
            self.cursor = (self.cursor + 1) % self.ring.len();
            let (ref out_tex, ref out_view) = self.ring[slot];

            let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut iv = None;
            self.video_device
                .CreateVideoProcessorInputView(src_tex, &self.enumerator, &iv_desc, Some(&mut iv))
                .context("CreateVideoProcessorInputView failed")?;
            let iv = iv.unwrap();

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(iv)),
                ..Default::default()
            }];
            let blt = self
                .video_context
                .VideoProcessorBlt(&self.processor, out_view, 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt.context("VideoProcessorBlt failed")?;
            Ok(out_tex.clone())
        }
    }
}

pub struct NativeNvencEncoder {
    handle: *mut NvencShimHandle,
    converter: Option<SurfaceConverter>,
    pub encoder_name: String,
    pub is_hdr10: bool,
    pub is_yuv444: bool,
    pub rfi_enabled: bool,
    force_next_idr: AtomicBool,
    last_encoded_ts_us: u64,
}

impl NativeNvencEncoder {
    pub(crate) fn validate_hdr_capture(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        self.converter
            .as_mut()
            .context("HDR capture converter unavailable")?
            .convert(texture)?;
        Ok(())
    }
}

// SAFETY: NativeNvencEncoder is owned and driven exclusively by the single video encode thread.
unsafe impl Send for NativeNvencEncoder {}

impl NativeNvencEncoder {
    pub fn try_new(
        cfg: &EncoderConfig,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> Result<Self> {
        if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
            unsafe { let _ = multithread.SetMultithreadProtected(true); }
        }
        let caps = probe_native_nvenc_capabilities();
        if !caps.is_available() {
            return Err(anyhow!("Native NVENC DLL unavailable on this GPU"));
        }

        // Enforce real hardware caps
        let use_yuv444 = cfg.yuv444
            && ((cfg.codec == VideoCodecId::Hevc && caps.supports_hevc_444 != 0)
                || (cfg.codec == VideoCodecId::H264 && caps.supports_h264_444 != 0));
        let use_hdr10 = cfg.hdr10
            && !use_yuv444
            && cfg.codec == VideoCodecId::Hevc
            && caps.supports_hevc_10bit != 0;

        let shim_cfg = NvencShimConfig {
            codec: match cfg.codec {
                VideoCodecId::H264 => 1,
                VideoCodecId::Hevc => 2,
            },
            width: cfg.out_width,
            height: cfg.out_height,
            fps: cfg.fps,
            bitrate_kbps: cfg.bitrate_kbps,
            full_range: if use_hdr10 { 0 } else if cfg.full_range { 1 } else { 0 },
            hdr10: if use_hdr10 { 1 } else { 0 },
            yuv444: if use_yuv444 { 1 } else { 0 },
        };

        let mut err_code: i32 = 0;
        let handle = unsafe { nvenc_shim_create(device.as_raw(), &shim_cfg, &mut err_code) };
        if handle.is_null() {
            return Err(anyhow!(
                "nvenc_shim_create failed (NVENCSTATUS={err_code}, hdr10={use_hdr10}, 444={use_yuv444})"
            ));
        }

        let conversion = if use_hdr10 {
            HdrConversion::new(device, context, cfg.out_width, cfg.out_height)
                .map(|c| Some(SurfaceConverter::Hdr(c)))
        } else if !use_yuv444 || cfg.src_width != cfg.out_width || cfg.src_height != cfg.out_height {
            let target_fmt = if use_yuv444 { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_NV12 };
            GpuSurfaceConverter::new(
                device,
                context,
                cfg.src_width,
                cfg.src_height,
                cfg.out_width,
                cfg.out_height,
                target_fmt,
                cfg.full_range,
            ).map(|c| Some(SurfaceConverter::Sdr(c)))
        } else {
            Ok(None)
        };
        let converter = match conversion {
            Ok(converter) => converter,
            Err(err) => {
                unsafe { nvenc_shim_destroy(handle) };
                return Err(err);
            }
        };

        let rfi_enabled = unsafe { nvenc_shim_is_rfi_enabled(handle) != 0 };
        let mode_tag = if use_yuv444 {
            "4:4:4"
        } else if use_hdr10 {
            "10-bit HDR10"
        } else {
            "8-bit Zero-Copy"
        };
        let encoder_name = format!("NVIDIA Native NVENC ({mode_tag})");
        info!(
            "Initialized {} {}x{}@{}fps {}kbps (RFI={})",
            encoder_name, cfg.out_width, cfg.out_height, cfg.fps, cfg.bitrate_kbps, rfi_enabled
        );

        Ok(Self {
            handle,
            converter,
            encoder_name,
            is_hdr10: use_hdr10,
            is_yuv444: use_yuv444,
            rfi_enabled,
            force_next_idr: AtomicBool::new(true),
            last_encoded_ts_us: 0,
        })
    }

    pub fn request_keyframe(&self) {
        self.force_next_idr.store(true, Ordering::Relaxed);
    }

    /// Reference Frame Invalidation (RFI): tells NVENC to discard corrupted reference frames
    /// and predict from an earlier clean DPB frame without triggering a massive IDR bitrate spike!
    pub fn invalidate_ref_frame(&mut self, lost_timestamp_us: u64) -> bool {
        if !self.rfi_enabled || lost_timestamp_us == 0 {
            return false;
        }
        let rc = unsafe { nvenc_shim_invalidate_ref_frames(self.handle, lost_timestamp_us) };
        if rc == 0 {
            true
        } else {
            warn!("nvEncInvalidateRefFrames returned {rc}; falling back to IDR");
            self.force_next_idr.store(true, Ordering::Relaxed);
            false
        }
    }

    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32, fps: u32) {
        let rc = unsafe { nvenc_shim_reconfigure_bitrate(self.handle, bitrate_kbps, fps) };
        if rc != 0 {
            warn!("nvEncReconfigureEncoder(bitrate={bitrate_kbps}) returned {rc}");
        }
    }

    pub fn encode_d3d11_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        timestamp_us: u64,
    ) -> Result<Vec<EncodedFrame>> {
        let converted;
        let input_tex: &ID3D11Texture2D = if let Some(ref mut conv) = self.converter {
            converted = conv.convert(bgra_tex)?;
            &converted
        } else {
            bgra_tex
        };

        let force_idr = if self.force_next_idr.swap(false, Ordering::Relaxed) { 1 } else { 0 };
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: u32 = 0;
        let mut out_is_idr: i32 = 0;

        let rc = unsafe {
            nvenc_shim_encode_d3d11(
                self.handle,
                input_tex.as_raw(),
                timestamp_us,
                force_idr,
                &mut out_ptr,
                &mut out_len,
                &mut out_is_idr,
            )
        };
        if rc != 0 {
            if force_idr != 0 {
                self.force_next_idr.store(true, Ordering::Relaxed);
            }
            return Err(anyhow!("nvenc_shim_encode_d3d11 failed (NVENCSTATUS={rc})"));
        }

        self.last_encoded_ts_us = timestamp_us;

        if out_ptr.is_null() || out_len == 0 {
            return Ok(Vec::new());
        }
        let data = unsafe {
            let slice = std::slice::from_raw_parts(out_ptr, out_len as usize);
            let vec = slice.to_vec();
            nvenc_shim_free_buffer(out_ptr);
            vec
        };

        Ok(vec![EncodedFrame {
            data,
            is_keyframe: out_is_idr != 0,
            timestamp_us,
        }])
    }

    pub fn last_encoded_timestamp_us(&self) -> u64 {
        self.last_encoded_ts_us
    }
}

impl Drop for NativeNvencEncoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { nvenc_shim_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_P010, DXGI_FORMAT_R16G16B16A16_FLOAT};

    fn make_test_d3d11_texture(
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
    ) -> (ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D) {
        unsafe {
            let (device, context) = create_nvidia_d3d11_device().expect("NVIDIA D3D11 device");

            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture)).unwrap();
            (device, context, texture.unwrap())
        }
    }

    fn sample_p010(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        encoder: &mut NativeNvencEncoder,
        source: &ID3D11Texture2D,
        white: f32,
    ) -> (u16, u16, u16) {
        unsafe {
            let mut view = None;
            dev.CreateRenderTargetView(source, None, Some(&mut view)).unwrap();
            ctx.ClearRenderTargetView(&view.unwrap(), &[white, white, white, 1.0]);
            let p010 = encoder.converter.as_mut().unwrap().convert(source).unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            p010.GetDesc(&mut desc);
            assert_eq!(desc.Format, DXGI_FORMAT_P010);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut readback = None;
            dev.CreateTexture2D(&desc, None, Some(&mut readback)).unwrap();
            let readback = readback.unwrap();
            ctx.CopyResource(&readback, &p010);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let y = map.pData.cast::<u16>().read_unaligned() >> 6;
            let uv = map.pData.cast::<u8>().add(map.RowPitch as usize * desc.Height as usize).cast::<u16>();
            let u = uv.read_unaligned() >> 6;
            let v = uv.add(1).read_unaligned() >> 6;
            ctx.Unmap(&readback, 0);
            (y, u, v)
        }
    }

    #[test]
    fn nvenc_native_hevc_10bit_p010_hdr10_zero_copy() {
        let caps = probe_native_nvenc_capabilities();
        println!("Native NVENC caps: {:?}", caps);
        if !caps.supports_hdr10() {
            println!("Skipping native NVENC HDR10 test (GPU lacks 10-bit HEVC NVENC)");
            return;
        }
        let (dev, ctx, fp16) = make_test_d3d11_texture(2560, 1440, DXGI_FORMAT_R16G16B16A16_FLOAT);
        let cfg = EncoderConfig {
            codec: VideoCodecId::Hevc,
            src_width: 2560,
            src_height: 1440,
            out_width: 2560,
            out_height: 1440,
            fps: 120,
            bitrate_kbps: 24_000,
            full_range: true,
            hdr10: true,
            yuv444: false,
        };
        let mut enc = NativeNvencEncoder::try_new(&cfg, &dev, &ctx).expect("HDR10 NVENC init");
        assert!(enc.is_hdr10);
        let white_80 = sample_p010(&dev, &ctx, &mut enc, &fp16, 1.0);
        let white_1000 = sample_p010(&dev, &ctx, &mut enc, &fp16, 12.5);
        println!("scRGB to studio-range P010 (Y, U, V): 80 nits={white_80:?}, 1000 nits={white_1000:?}");
        assert!(white_80.0.abs_diff(490) <= 4);
        assert!(white_1000.0.abs_diff(723) <= 4);
        assert_eq!((white_80.1, white_80.2, white_1000.1, white_1000.2), (512, 512, 512, 512));
        let t0 = std::time::Instant::now();
        let mut total_bytes = 0usize;
        let mut got_idr = false;
        for i in 0..20u64 {
            let frames = enc.encode_d3d11_texture(&fp16, (i + 1) * 8_333).unwrap();
            for f in frames {
                total_bytes += f.data.len();
                if f.is_keyframe {
                    got_idr = true;
                }
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "Stage 4 PASS: 2K 10-bit P010 HDR10 HEVC via {}: 20 frames in {:.2}ms ({:.2} ms/frame), {} bytes, idr={}",
            enc.encoder_name,
            ms,
            ms / 20.0,
            total_bytes,
            got_idr
        );
        assert!(got_idr);
        assert!(total_bytes > 1000);
        assert!(ms / 20.0 < 8.0, "HDR10 encode too slow: {:.2}ms/frame", ms / 20.0);
    }

    #[test]
    fn nvenc_native_hevc_yuv444_and_rfi_zero_copy() {
        let caps = probe_native_nvenc_capabilities();
        if !caps.supports_yuv444() {
            println!("Skipping native NVENC 4:4:4 test (GPU lacks 4:4:4 NVENC)");
            return;
        }
        let (dev, ctx, bgra) = make_test_d3d11_texture(2560, 1440, DXGI_FORMAT_B8G8R8A8_UNORM);
        let cfg = EncoderConfig {
            codec: VideoCodecId::Hevc,
            src_width: 2560,
            src_height: 1440,
            out_width: 2560,
            out_height: 1440,
            fps: 120,
            bitrate_kbps: 24_000,
            full_range: true,
            hdr10: false,
            yuv444: true,
        };
        let mut enc = NativeNvencEncoder::try_new(&cfg, &dev, &ctx).expect("YUV444 NVENC init");
        assert!(enc.is_yuv444);
        let t0 = std::time::Instant::now();
        let mut total_bytes = 0usize;
        let mut rfi_ok = false;
        for i in 0..20u64 {
            let ts = (i + 1) * 8_333;
            let frames = enc.encode_d3d11_texture(&bgra, ts).unwrap();
            for f in frames {
                total_bytes += f.data.len();
            }
            if i == 5 && enc.rfi_enabled {
                rfi_ok = enc.invalidate_ref_frame(ts);
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "Stage 4 PASS: 2K True YUV 4:4:4 HEVC via {}: 20 frames in {:.2}ms ({:.2} ms/frame), {} bytes, RFI={}",
            enc.encoder_name,
            ms,
            ms / 20.0,
            total_bytes,
            rfi_ok
        );
        assert!(total_bytes > 1000);
        if enc.rfi_enabled {
            assert!(rfi_ok, "expected nvEncInvalidateRefFrames to succeed");
        }
    }

    #[test]
    fn nvenc_native_12_cycle_session_leak_guard() {
        let caps = probe_native_nvenc_capabilities();
        if !caps.is_available() {
            println!("Skipping 12-cycle NVENC leak guard (non-NVIDIA GPU)");
            return;
        }
        let (dev, ctx, bgra) = make_test_d3d11_texture(1920, 1080, DXGI_FORMAT_B8G8R8A8_UNORM);
        let cfg = EncoderConfig {
            codec: VideoCodecId::Hevc,
            src_width: 1920,
            src_height: 1080,
            out_width: 1920,
            out_height: 1080,
            fps: 120,
            bitrate_kbps: 20_000,
            full_range: true,
            hdr10: false,
            yuv444: false,
        };
        for cycle in 1..=12u32 {
            let mut enc = NativeNvencEncoder::try_new(&cfg, &dev, &ctx)
                .unwrap_or_else(|e| panic!("NVENC session leak detected on cycle {cycle}/12: {e:#}"));
            let mut bytes = 0usize;
            for f in 0..3u64 {
                let out = enc.encode_d3d11_texture(&bgra, (f + 1) * 8_333).unwrap();
                for pkt in out {
                    bytes += pkt.data.len();
                }
            }
            assert!(bytes > 200, "cycle {cycle} produced empty bitstream");
            drop(enc);
        }
        println!("B12 PASS: 12 consecutive Native NVENC create/encode/destroy cycles succeeded with 0 session leaks!");
    }
}
