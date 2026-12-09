//! Ultra-low-latency Windows D3D11 Zero-Copy Hardware Video Encoder (H.264 / HEVC).
//! - Automatically prefers GPU Hardware MFTs (NVIDIA NVENC / Intel QSV / AMD AMF)
//! - Uses `MFCreateDXGIDeviceManager` + `MFT_MESSAGE_SET_D3D_MANAGER` + `MFCreateDXGISurfaceBuffer`
//!   so BGRA -> NV12 VideoProcessor output stays 100% in VRAM with ZERO PCIe CPU readback!
//! - Explicitly programs BT.709 Full-Range (0–255) color space on BOTH D3D11 VideoProcessor
//!   and H.264/HEVC SPS VUI metadata so text & dark shadows match local Windows 1:1.

mod hdr_conversion;
pub mod nvenc_native;

use std::collections::VecDeque;
use std::sync::Once;

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::media::VideoCodecId;
use tracing::{debug, info, warn};
use windows::core::{s, w, Interface, GUID, IUnknown, VARIANT};
use windows::Win32::Foundation::{FreeLibrary, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator,
    IMFMediaType, IMFSample, IMFShutdown, IMFTransform, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFNominalRange_0_255,
    MFNominalRange_16_235, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
    MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, METransformHaveOutput,
    METransformNeedInput, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_EVENT_FLAG_NONE, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFMediaType_Video, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// CodecAPI GUIDs (standard Windows codecapi.h constants)
const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
const CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID =
    GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const RATE_CONTROL_LOW_DELAY_VBR: u32 = 4;

static MF_INIT: Once = Once::new();

pub fn init_media_foundation() {
    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    });
}

/// Probes `nvEncodeAPI64.dll` dynamically via `NvEncodeAPIGetMaxSupportedVersion`
/// to report the NVIDIA driver's exact NVENC ABI version `(major, minor)`.
pub fn probe_nvenc_dll_version() -> Option<(u32, u32)> {
    unsafe {
        let lib = LoadLibraryW(w!("nvEncodeAPI64.dll")).ok()?;
        let sym = GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion"));
        let res = if let Some(proc_fn) = sym {
            type GetMaxVerFn = unsafe extern "system" fn(*mut u32) -> i32;
            let func: GetMaxVerFn = std::mem::transmute(proc_fn);
            let mut ver: u32 = 0;
            if func(&mut ver) == 0 {
                Some((ver >> 4, ver & 0xF))
            } else {
                None
            }
        } else {
            None
        };
        let _ = FreeLibrary(lib);
        res
    }
}

#[inline]
fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec: VideoCodecId,
    pub src_width: u32,
    pub src_height: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub full_range: bool,
    pub hdr10: bool,
    pub yuv444: bool,
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub timestamp_us: u64,
}

const NV12_RING_SIZE: usize = 4;

/// GPU D3D11 VideoProcessor BGRA -> NV12 converter & scaler with explicit BT.709 Full-Range support.
/// Uses a 4-surface VRAM ring so zero-copy hardware encoders can pipeline asynchronously without contention.
struct GpuNv12Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    nv12_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    ring_cursor: usize,
    nv12_staging: ID3D11Texture2D,
    out_width: u32,
    out_height: u32,
}

impl GpuNv12Converter {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        out_w: u32,
        out_h: u32,
        full_range: bool,
    ) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device
                .cast()
                .context("D3D11Device does not expose ID3D11VideoDevice")?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .context("D3D11DeviceContext does not expose ID3D11VideoContext")?;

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

            // Explicit BT.709 Full-Range / Studio-Range color pipeline (zero washed-out blacks!)
            if let Ok(vc1) = context.cast::<ID3D11VideoContext1>() {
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

            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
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

            let mut nv12_ring = Vec::with_capacity(NV12_RING_SIZE);
            for _ in 0..NV12_RING_SIZE {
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
                nv12_ring.push((tex, ov.unwrap()));
            }

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..rt_desc
            };
            let mut nv12_staging = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut nv12_staging))?;
            let nv12_staging = nv12_staging.unwrap();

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
                nv12_ring,
                ring_cursor: 0,
                nv12_staging,
                out_width: out_w,
                out_height: out_h,
            })
        }
    }

    /// Pure VRAM GPU BGRA -> NV12 conversion returning the target VRAM texture (ZERO CPU copy!).
    fn convert_to_nv12_texture(&mut self, bgra_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        unsafe {
            let slot = self.ring_cursor;
            self.ring_cursor = (self.ring_cursor + 1) % self.nv12_ring.len();
            let (ref nv12_tex, ref output_view) = self.nv12_ring[slot];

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
            let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
            self.video_device
                .CreateVideoProcessorInputView(
                    bgra_tex,
                    &self.enumerator,
                    &iv_desc,
                    Some(&mut input_view),
                )
                .context("CreateVideoProcessorInputView failed")?;
            let input_view = input_view.unwrap();

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            }];
            let blt_res = self
                .video_context
                .VideoProcessorBlt(&self.processor, output_view, 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt_res.context("VideoProcessorBlt failed")?;

            Ok(nv12_tex.clone())
        }
    }

    /// Fallback staging copy if D3D11 zero-copy MFT manager is unavailable on this GPU/driver.
    fn copy_nv12_texture_to_cpu(
        &self,
        context: &ID3D11DeviceContext,
        nv12_tex: &ID3D11Texture2D,
        dst_nv12: &mut Vec<u8>,
    ) -> Result<()> {
        unsafe {
            context.CopyResource(&self.nv12_staging, nv12_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.nv12_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            let w = self.out_width as usize;
            let h = self.out_height as usize;
            let pitch = mapped.RowPitch as usize;
            let y_size = w * h;
            let uv_size = w * (h / 2);
            dst_nv12.resize(y_size + uv_size, 0);

            let src_base = mapped.pData as *const u8;
            for row in 0..h {
                let s = std::slice::from_raw_parts(src_base.add(row * pitch), w);
                dst_nv12[row * w..(row + 1) * w].copy_from_slice(s);
            }
            let uv_base = src_base.add(h * pitch);
            for row in 0..(h / 2) {
                let s = std::slice::from_raw_parts(uv_base.add(row * pitch), w);
                dst_nv12[y_size + row * w..y_size + (row + 1) * w].copy_from_slice(s);
            }

            context.Unmap(&self.nv12_staging, 0);
            Ok(())
        }
    }
}

pub fn list_encoders(codec: VideoCodecId) -> Vec<(String, bool)> {
    init_media_foundation();
    let mut out = Vec::new();
    let subtype = match codec {
        VideoCodecId::H264 => MFVideoFormat_H264,
        VideoCodecId::Hevc => MFVideoFormat_HEVC,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };

    for (flags, is_hw) in [
        (MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, true),
        (
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            false,
        ),
    ] {
        unsafe {
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut activates,
                &mut count,
            )
            .is_ok()
                && !activates.is_null()
            {
                let slice = std::slice::from_raw_parts(activates, count as usize);
                for act in slice.iter().flatten() {
                    let name = get_friendly_name(act);
                    if !out.iter().any(|(n, _)| n == &name) {
                        out.push((name, is_hw));
                    }
                }
                std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(activates, count as usize));
                CoTaskMemFree(Some(activates as *const _));
            }
        }
    }
    out
}

fn get_friendly_name(act: &IMFActivate) -> String {
    unsafe {
        let mut len = 0u32;
        if act
            .GetStringLength(&MFT_FRIENDLY_NAME_Attribute)
            .map(|l| len = l)
            .is_ok()
        {
            let mut buf = vec![0u16; (len + 1) as usize];
            if act
                .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
                .is_ok()
            {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return String::from_utf16_lossy(&buf[..end]);
            }
        }
    }
    "Unknown MFT".to_string()
}

pub struct VideoEncoder {
    pub config: EncoderConfig,
    pub encoder_name: String,
    pub is_hardware: bool,
    pub is_zero_copy_d3d11: bool,
    pub is_hdr10: bool,
    pub is_yuv444: bool,
    pub rfi_enabled: bool,
    native_nvenc: Option<nvenc_native::NativeNvencEncoder>,
    mft: Option<IMFTransform>,
    _dxgi_manager: Option<IMFDXGIDeviceManager>,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    is_async: bool,
    mft_provides_samples: bool,
    pending_input_event: bool,
    output_buf_size: u32,
    gpu_converter: Option<GpuNv12Converter>,
    nv12_buf: Vec<u8>,
    frame_index: u64,
    pending_outputs: VecDeque<EncodedFrame>,
    cached_param_sets: Vec<u8>,
}

impl VideoEncoder {
    pub fn new(
        config: EncoderConfig,
        d3d_device: Option<&ID3D11Device>,
        d3d_context: Option<&ID3D11DeviceContext>,
    ) -> Result<Self> {
        let mut cfg = config;
        cfg.out_width = (cfg.out_width.max(320)) & !1;
        cfg.out_height = (cfg.out_height.max(240)) & !1;

        // Stage 4: Prefer native `nvEncodeAPI64.dll` zero-copy backend on NVIDIA GPUs
        // (unlocks true 10-bit P010 HDR10, true YUV 4:4:4, and RFI reference frame invalidation!)
        if let (Some(dev), Some(ctx)) = (d3d_device, d3d_context) {
            match nvenc_native::NativeNvencEncoder::try_new(&cfg, dev, ctx) {
                Ok(nv) => {
                    let encoder_name = nv.encoder_name.clone();
                    let is_hdr10 = nv.is_hdr10;
                    let is_yuv444 = nv.is_yuv444;
                    let rfi_enabled = nv.rfi_enabled;
                    return Ok(Self {
                        config: cfg,
                        encoder_name,
                        is_hardware: true,
                        is_zero_copy_d3d11: true,
                        is_hdr10,
                        is_yuv444,
                        rfi_enabled,
                        native_nvenc: Some(nv),
                        mft: None,
                        _dxgi_manager: None,
                        event_gen: None,
                        codec_api: None,
                        is_async: false,
                        mft_provides_samples: false,
                        pending_input_event: false,
                        output_buf_size: 0,
                        gpu_converter: None,
                        nv12_buf: Vec::new(),
                        frame_index: 0,
                        pending_outputs: VecDeque::new(),
                        cached_param_sets: Vec::new(),
                    });
                }
                Err(e) => {
                    if cfg.hdr10 || cfg.yuv444 {
                        warn!("Native NVENC unavailable for HDR10/4:4:4 ({e}); falling back to 8-bit SDR MFT");
                    } else {
                        debug!("Native NVENC skipped ({e}); using Hardware MFT");
                    }
                }
            }
        }

        init_media_foundation();

        let subtype = match cfg.codec {
            VideoCodecId::H264 => MFVideoFormat_H264,
            VideoCodecId::Hevc => MFVideoFormat_HEVC,
        };

        let preferred_vendor = d3d_device.and_then(nvenc_native::d3d11_device_vendor_id);
        let candidates = Self::enumerate_candidate_mfts(subtype, preferred_vendor);
        let mut last_err: Option<anyhow::Error> = None;

        for (mft, encoder_name, is_hardware) in candidates {
            let mft_cleanup = mft.clone();
            match Self::try_init_mft(
                mft,
                encoder_name.clone(),
                is_hardware,
                cfg.clone(),
                subtype,
                d3d_device,
                d3d_context,
            ) {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    // Explicitly shut down failed async Hardware MFT so it never leaks an NVENC/QSV session!
                    unsafe {
                        if let Ok(sh) = mft_cleanup.cast::<IMFShutdown>() {
                            let _ = sh.Shutdown();
                        }
                    }
                    warn!("Encoder MFT '{}' init failed ({e:#}), trying next candidate...", encoder_name);
                    last_err = Some(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow!("No suitable Media Foundation encoder found")))
    }

    fn try_init_mft(
        mft: IMFTransform,
        encoder_name: String,
        is_hardware: bool,
        cfg: EncoderConfig,
        subtype: GUID,
        d3d_device: Option<&ID3D11Device>,
        d3d_context: Option<&ID3D11DeviceContext>,
    ) -> Result<Self> {
        unsafe {
            // Unlock async MFT before touching D3D manager or media types
            let mut is_async = false;
            if let Ok(attrs) = mft.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .context("Failed to unlock async MFT")?;
                    is_async = true;
                }
            }

            // Try binding D3D11 device directly into the Hardware MFT for true zero-copy VRAM encoding!
            let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
            let mut is_zero_copy_d3d11 = false;
            if is_hardware {
                if let Some(dev) = d3d_device {
                    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    let mut reset_token = 0u32;
                    let mut mgr: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                        if let Some(mgr) = mgr {
                            let dev_unk: IUnknown = dev.cast()?;
                            if mgr.ResetDevice(&dev_unk, reset_token).is_ok() {
                                let raw_ptr = mgr.as_raw() as usize;
                                if mft
                                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw_ptr)
                                    .is_ok()
                                {
                                    is_zero_copy_d3d11 = true;
                                    dxgi_manager = Some(mgr);
                                }
                            }
                        }
                    }
                }
            }

            let codec_api: Option<ICodecAPI> = mft.cast().ok();
            Self::configure_codec_api(codec_api.as_ref(), cfg.bitrate_kbps, cfg.fps);

            let nominal_range = if cfg.full_range {
                MFNominalRange_0_255.0 as u32
            } else {
                MFNominalRange_16_235.0 as u32
            };

            // Output Type with explicit BT.709 Full-Range / Studio-Range VUI signaling
            let out_type: IMFMediaType = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.out_width, cfg.out_height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range);
            let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            if cfg.codec == VideoCodecId::H264 {
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 77);
            }
            mft.SetOutputType(0, &out_type, 0)
                .context("MFT SetOutputType failed")?;

            // Input Type (NV12, BT.709 Full-Range)
            let in_type: IMFMediaType = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.out_width, cfg.out_height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps, 1))?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range);
            let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            mft.SetInputType(0, &in_type, 0)
                .context("MFT SetInputType failed")?;

            let out_stream_info = mft.GetOutputStreamInfo(0)?;
            let mft_provides_samples =
                (out_stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let output_buf_size = out_stream_info.cbSize.max(cfg.out_width * cfg.out_height);

            Self::configure_codec_api(codec_api.as_ref(), cfg.bitrate_kbps, cfg.fps);

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let event_gen = if is_async {
                Some(mft.cast::<IMFMediaEventGenerator>()?)
            } else {
                None
            };

            let gpu_converter = match (d3d_device, d3d_context) {
                (Some(dev), Some(ctx)) => {
                    match GpuNv12Converter::new(
                        dev,
                        ctx,
                        cfg.src_width,
                        cfg.src_height,
                        cfg.out_width,
                        cfg.out_height,
                        cfg.full_range,
                    ) {
                        Ok(conv) => Some(conv),
                        Err(e) => {
                            warn!("GPU VideoProcessor unavailable ({e}), falling back to CPU NV12");
                            None
                        }
                    }
                }
                _ => None,
            };

            let nvenc_ver = probe_nvenc_dll_version()
                .map(|(maj, min)| format!("NVENC API {maj}.{min}"))
                .unwrap_or_else(|| "Generic MFT".to_string());

            info!(
                "Selected {:?} encoder: {} (hw={}, zero_copy_d3d11={}, full_range={}, {}) {}x{} @{}fps {}kbps",
                cfg.codec,
                encoder_name,
                is_hardware,
                is_zero_copy_d3d11,
                cfg.full_range,
                nvenc_ver,
                cfg.out_width,
                cfg.out_height,
                cfg.fps,
                cfg.bitrate_kbps
            );

            Ok(Self {
                config: cfg,
                encoder_name,
                is_hardware,
                is_zero_copy_d3d11,
                is_hdr10: false,
                is_yuv444: false,
                rfi_enabled: false,
                native_nvenc: None,
                mft: Some(mft),
                _dxgi_manager: dxgi_manager,
                event_gen,
                codec_api,
                is_async,
                mft_provides_samples,
                pending_input_event: false,
                output_buf_size,
                gpu_converter,
                nv12_buf: Vec::new(),
                frame_index: 0,
                pending_outputs: VecDeque::new(),
                cached_param_sets: Vec::new(),
            })
        }
    }

    fn enumerate_candidate_mfts(
        subtype: GUID,
        preferred_vendor: Option<u32>,
    ) -> Vec<(IMFTransform, String, bool)> {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let mut result = Vec::new();

        unsafe {
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut activates,
                &mut count,
            )
            .is_ok()
                && !activates.is_null()
                && count > 0
            {
                let slice = std::slice::from_raw_parts(activates, count as usize);
                let mut candidates: Vec<(usize, String)> = slice
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| a.as_ref().map(|act| (i, get_friendly_name(act))))
                    .collect();
                // Match capture D3D11 adapter vendor first (prevents Optimus Intel/NVIDIA mismatch 0xC00D6D76!)
                candidates.sort_by_key(|(_, name)| {
                    let u = name.to_uppercase();
                    let is_nv = u.contains("NVIDIA") || u.contains("NVENC");
                    let is_intel = u.contains("INTEL") || u.contains("QSV");
                    let is_amd = u.contains("AMD");
                    match preferred_vendor {
                        Some(0x8086) => if is_intel { 0 } else if is_nv { 1 } else if is_amd { 2 } else { 3 },
                        Some(0x1002) => if is_amd { 0 } else if is_nv { 1 } else if is_intel { 2 } else { 3 },
                        _ => if is_nv { 0 } else if is_intel { 1 } else if is_amd { 2 } else { 3 },
                    }
                });

                for (idx, name) in candidates {
                    if let Some(act) = &slice[idx] {
                        if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                            result.push((mft, name, true));
                        }
                    }
                }
                std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(activates, count as usize));
                CoTaskMemFree(Some(activates as *const _));
            }

            let mut sw_activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut sw_count = 0u32;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut sw_activates,
                &mut sw_count,
            )
            .is_ok()
                && !sw_activates.is_null()
                && sw_count > 0
            {
                let slice = std::slice::from_raw_parts(sw_activates, sw_count as usize);
                for act in slice.iter().flatten() {
                    let name = get_friendly_name(act);
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        result.push((mft, name, false));
                    }
                }
                std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(sw_activates, sw_count as usize));
                CoTaskMemFree(Some(sw_activates as *const _));
            }
        }

        result
    }

    fn configure_codec_api(api: Option<&ICodecAPI>, bitrate_kbps: u32, fps: u32) {
        let Some(api) = api else { return };
        unsafe {
            let v_true = VARIANT::from(true);
            let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v_true);

            let v_rc = VARIANT::from(RATE_CONTROL_LOW_DELAY_VBR);
            let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, &v_rc);

            let v_br = VARIANT::from(bitrate_kbps.saturating_mul(1000));
            let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &v_br);

            let v_b = VARIANT::from(0u32);
            let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, &v_b);

            let v_gop = VARIANT::from(fps.saturating_mul(5).max(120));
            let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &v_gop);

            let v_speed = VARIANT::from(25u32);
            let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, &v_speed);
        }
    }

    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        let fps = self.config.fps;
        self.set_bitrate_and_fps(bitrate_kbps, fps);
    }

    pub fn validate_hdr_capture(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        self.native_nvenc
            .as_mut()
            .context("HDR capture requires native NVENC")?
            .validate_hdr_capture(texture)
    }

    /// Reconfigures target bitrate and frame rate dynamically without tearing down the encoder session.
    pub fn set_bitrate_and_fps(&mut self, bitrate_kbps: u32, fps: u32) {
        self.config.bitrate_kbps = bitrate_kbps.clamp(1000, 150_000);
        self.config.fps = fps.clamp(15, 144);
        if let Some(ref mut nv) = self.native_nvenc {
            nv.set_bitrate_kbps(self.config.bitrate_kbps, self.config.fps);
            return;
        }
        if let Some(ref api) = self.codec_api {
            unsafe {
                let v = VARIANT::from(self.config.bitrate_kbps.saturating_mul(1000));
                let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &v);
            }
        }
    }

    pub fn force_keyframe(&self) {
        if let Some(ref nv) = self.native_nvenc {
            nv.request_keyframe();
            return;
        }
        if let Some(ref api) = self.codec_api {
            unsafe {
                let v = VARIANT::from(1u32);
                let _ = api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &v);
            }
        }
    }

    /// Reference Frame Invalidation (RFI) for artifact-free packet-loss recovery on NVIDIA NVENC.
    /// Returns `true` if RFI was issued; returns `false` if unavailable (caller should fall back to IDR).
    pub fn invalidate_ref_frame(&mut self, lost_timestamp_us: u64) -> bool {
        if let Some(ref mut nv) = self.native_nvenc {
            return nv.invalidate_ref_frame(lost_timestamp_us);
        }
        false
    }

    /// Encodes a GPU BGRA D3D11 texture:
    /// - Ultra-fast path (NVIDIA): Native `nvEncodeAPI64.dll` zero-copy D3D11 (8-bit NV12 / 10-bit P010 HDR10 / 4:4:4 ARGB)
    /// - Fast path (Intel/AMD): Zero-copy VRAM BGRA -> NV12 VideoProcessor -> DXGI Surface IMFSample -> QSV/AMF!
    /// - Fallback: Staging NV12 copy if D3D manager isn't supported on the encoder MFT.
    pub fn encode_d3d11_texture(
        &mut self,
        context: &ID3D11DeviceContext,
        bgra_tex: &ID3D11Texture2D,
        timestamp_us: u64,
    ) -> Result<Vec<EncodedFrame>> {
        if let Some(ref mut nv) = self.native_nvenc {
            let frames = nv.encode_d3d11_texture(bgra_tex, timestamp_us)?;
            let mut normalized = Vec::with_capacity(frames.len());
            for f in frames {
                let (data, is_kf) = self.normalize_annex_b(f.data);
                normalized.push(EncodedFrame {
                    data,
                    is_keyframe: f.is_keyframe || is_kf,
                    timestamp_us: f.timestamp_us,
                });
            }
            return Ok(normalized);
        }
        let nv12_tex = {
            let conv = self
                .gpu_converter
                .as_mut()
                .ok_or_else(|| anyhow!("GPU VideoProcessor converter not initialized"))?;
            conv.convert_to_nv12_texture(bgra_tex)?
        };

        if self.is_zero_copy_d3d11 {
            match self.build_dxgi_surface_sample(&nv12_tex, timestamp_us) {
                Ok(sample) => {
                    let res = if self.is_async {
                        self.encode_async(sample, timestamp_us)
                    } else {
                        self.encode_sync(sample, timestamp_us)
                    };
                    if res.is_ok() {
                        return res;
                    }
                    warn!("Zero-copy D3D11 sample encode failed ({:?}), falling back to staging NV12", res.err());
                    self.is_zero_copy_d3d11 = false;
                }
                Err(e) => {
                    warn!("MFCreateDXGISurfaceBuffer failed ({e}), falling back to staging NV12");
                    self.is_zero_copy_d3d11 = false;
                }
            }
        }

        let conv = self.gpu_converter.as_ref().unwrap();
        conv.copy_nv12_texture_to_cpu(context, &nv12_tex, &mut self.nv12_buf)?;
        let buf = std::mem::take(&mut self.nv12_buf);
        let res = self.encode_nv12(&buf, timestamp_us);
        self.nv12_buf = buf;
        res
    }

    fn build_dxgi_surface_sample(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        timestamp_us: u64,
    ) -> Result<IMFSample> {
        unsafe {
            let sample: IMFSample = MFCreateSample()?;
            let unk: IUnknown = nv12_tex.cast()?;
            let buffer: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &unk, 0, false)?;
            let nv12_len = (self.config.out_width * self.config.out_height * 3) / 2;
            let _ = buffer.SetCurrentLength(nv12_len);
            sample.AddBuffer(&buffer)?;

            let duration_100ns = (10_000_000u64 / self.config.fps.max(1) as u64) as i64;
            let sample_time = (timestamp_us * 10) as i64;
            sample.SetSampleTime(sample_time)?;
            sample.SetSampleDuration(duration_100ns)?;
            self.frame_index += 1;
            Ok(sample)
        }
    }

    /// Encodes a tightly packed NV12 CPU frame (`out_width * out_height * 3 / 2` bytes).
    pub fn encode_nv12(&mut self, nv12_bytes: &[u8], timestamp_us: u64) -> Result<Vec<EncodedFrame>> {
        let expected = (self.config.out_width as usize * self.config.out_height as usize * 3) / 2;
        if nv12_bytes.len() < expected {
            return Err(anyhow!(
                "NV12 buffer too small: {} < {}",
                nv12_bytes.len(),
                expected
            ));
        }

        let sample = self.build_input_sample(&nv12_bytes[..expected], timestamp_us)?;
        if self.is_async {
            self.encode_async(sample, timestamp_us)
        } else {
            self.encode_sync(sample, timestamp_us)
        }
    }

    fn build_input_sample(&mut self, nv12: &[u8], timestamp_us: u64) -> Result<IMFSample> {
        unsafe {
            let sample: IMFSample = MFCreateSample()?;
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            sample.AddBuffer(&buffer)?;

            let duration_100ns = (10_000_000u64 / self.config.fps.max(1) as u64) as i64;
            let sample_time = (timestamp_us * 10) as i64;
            sample.SetSampleTime(sample_time)?;
            sample.SetSampleDuration(duration_100ns)?;
            self.frame_index += 1;
            Ok(sample)
        }
    }

    fn encode_async(&mut self, sample: IMFSample, timestamp_us: u64) -> Result<Vec<EncodedFrame>> {
        let ev_gen = self
            .event_gen
            .clone()
            .ok_or_else(|| anyhow!("async MFT missing event generator"))?;
        let mut results = Vec::new();
        while let Some(f) = self.pending_outputs.pop_front() {
            results.push(f);
        }

        let mut fed_input = self.pending_input_event;
        if fed_input {
            let mft = self.mft.as_ref().ok_or_else(|| anyhow!("MFT missing"))?;
            unsafe { mft.ProcessInput(0, &sample, 0)?; }
            self.pending_input_event = false;
        }
        for _ in 0..12 {
            let event = unsafe { ev_gen.GetEvent(MF_EVENT_FLAG_NONE)? };
            let ev_type = unsafe { event.GetType()? };

            if ev_type == METransformNeedInput.0 as u32 {
                if !fed_input {
                    let mft = self.mft.as_ref().ok_or_else(|| anyhow!("MFT missing"))?;
                    unsafe {
                        mft.ProcessInput(0, &sample, 0)?;
                    }
                    fed_input = true;
                    if self.frame_index <= 2 {
                        break;
                    }
                } else {
                    self.pending_input_event = true;
                    break;
                }
            } else if ev_type == METransformHaveOutput.0 as u32 {
                if let Some(frame) = self.pull_output(timestamp_us)? {
                    results.push(frame);
                }
                if fed_input {
                    break;
                }
            } else {
                debug!("Unhandled async MFT event type: {ev_type}");
            }
        }
        Ok(results)
    }

    fn encode_sync(&mut self, sample: IMFSample, timestamp_us: u64) -> Result<Vec<EncodedFrame>> {
        let mft = self.mft.as_ref().ok_or_else(|| anyhow!("MFT missing"))?;
        unsafe {
            mft.ProcessInput(0, &sample, 0)?;
        }
        let mut results = Vec::new();
        loop {
            match self.pull_output(timestamp_us) {
                Ok(Some(frame)) => results.push(frame),
                Ok(None) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(results)
    }

    fn pull_output(&mut self, fallback_ts_us: u64) -> Result<Option<EncodedFrame>> {
        let mft = self.mft.as_ref().ok_or_else(|| anyhow!("MFT missing"))?.clone();
        unsafe {
            let allocated_sample = if self.mft_provides_samples {
                None
            } else {
                let s: IMFSample = MFCreateSample()?;
                let b: IMFMediaBuffer = MFCreateMemoryBuffer(self.output_buf_size)?;
                s.AddBuffer(&b)?;
                Some(s)
            };

            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(allocated_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let res = mft.ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

            let sample_opt = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
            let _events_opt = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

            match res {
                Ok(()) => {
                    let Some(sample) = sample_opt else {
                        return Ok(None);
                    };
                    let buf = sample.ConvertToContiguousBuffer()?;
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut cur_len = 0u32;
                    buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
                    if cur_len == 0 || ptr.is_null() {
                        buf.Unlock()?;
                        return Ok(None);
                    }
                    let raw = std::slice::from_raw_parts(ptr, cur_len as usize).to_vec();
                    buf.Unlock()?;

                    let ts_us = sample
                        .GetSampleTime()
                        .map(|t| (t.max(0) as u64) / 10)
                        .unwrap_or(fallback_ts_us);

                    let (data, is_keyframe) = self.normalize_annex_b(raw);
                    Ok(Some(EncodedFrame {
                        data,
                        is_keyframe,
                        timestamp_us: ts_us,
                    }))
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    if let Ok(new_type) = mft.GetOutputAvailableType(0, 0) {
                        let _ = mft.SetOutputType(0, &new_type, 0);
                    }
                    Ok(None)
                }
                Err(e) => Err(anyhow!("MFT ProcessOutput failed: {e}")),
            }
        }
    }

    fn normalize_annex_b(&mut self, raw: Vec<u8>) -> (Vec<u8>, bool) {
        let mut is_keyframe = false;
        let mut has_param_sets = false;
        let mut param_bytes = Vec::new();

        let nalus = split_annex_b(&raw);
        for nalu in &nalus {
            if nalu.is_empty() {
                continue;
            }
            match self.config.codec {
                VideoCodecId::H264 => {
                    let nalu_type = nalu[0] & 0x1F;
                    if nalu_type == 7 || nalu_type == 8 {
                        has_param_sets = true;
                        param_bytes.extend_from_slice(&[0, 0, 0, 1]);
                        param_bytes.extend_from_slice(nalu);
                    } else if nalu_type == 5 {
                        is_keyframe = true;
                    }
                }
                VideoCodecId::Hevc => {
                    let nalu_type = (nalu[0] >> 1) & 0x3F;
                    if nalu_type == 32 || nalu_type == 33 || nalu_type == 34 {
                        has_param_sets = true;
                        param_bytes.extend_from_slice(&[0, 0, 0, 1]);
                        param_bytes.extend_from_slice(nalu);
                    } else if nalu_type == 19 || nalu_type == 20 {
                        is_keyframe = true;
                    }
                }
            }
        }

        if has_param_sets {
            self.cached_param_sets = param_bytes;
        }

        if is_keyframe && !has_param_sets && !self.cached_param_sets.is_empty() {
            let mut combined = Vec::with_capacity(self.cached_param_sets.len() + raw.len());
            combined.extend_from_slice(&self.cached_param_sets);
            combined.extend_from_slice(&raw);
            return (combined, true);
        }

        (raw, is_keyframe)
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        if let Some(ref mft) = self.mft {
            unsafe {
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                // Critical on NVIDIA/Intel async Hardware MFTs: release GPU encode session immediately!
                if let Ok(sh) = mft.cast::<IMFShutdown>() {
                    let _ = sh.Shutdown();
                }
            }
        }
    }
}

/// Narkowicz ACES Filmic SDR Tone Mapping (`scRGB linear -> sRGB 0..1`) so Windows HDR desktops
/// stream with crisp highlights and accurate colors even to SDR iPad/iPhone displays (V5 M7).
#[inline]
pub fn aces_tonemap_channel(x: f32) -> f32 {
    let v = x.max(0.0);
    let a = 2.51f32;
    let b = 0.03f32;
    let c = 2.43f32;
    let d = 0.59f32;
    let e = 0.14f32;
    let mapped = (v * (a * v + b)) / (v * (c * v + d) + e);
    let clamped = mapped.clamp(0.0, 1.0);
    // Linear -> sRGB gamma transfer
    if clamped <= 0.0031308 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

/// CPU BGRA -> NV12 converter (BT.709 Full-Range 0..255) fallback if GPU VideoProcessor is unavailable.
pub fn bgra_to_nv12_cpu(bgra: &[u8], width: usize, height: usize, out_nv12: &mut Vec<u8>) {
    let y_size = width * height;
    let uv_stride = width.div_ceil(2) * 2;
    let uv_size = uv_stride * height.div_ceil(2);
    out_nv12.resize(y_size + uv_size, 0);

    for y in 0..height {
        let row_bgra = &bgra[y * width * 4..(y + 1) * width * 4];
        let row_y = &mut out_nv12[y * width..(y + 1) * width];
        for x in 0..width {
            let b = row_bgra[x * 4] as i32;
            let g = row_bgra[x * 4 + 1] as i32;
            let r = row_bgra[x * 4 + 2] as i32;
            // BT.709 Full-Range Y = 0.2126 R + 0.7152 G + 0.0722 B
            let luma = (54 * r + 183 * g + 18 * b + 128) >> 8;
            row_y[x] = luma.clamp(0, 255) as u8;
        }
    }

    for y in (0..height).step_by(2) {
        let uv_row = &mut out_nv12[y_size + (y / 2) * uv_stride..y_size + (y / 2 + 1) * uv_stride];
        let r0 = &bgra[y * width * 4..(y + 1) * width * 4];
        let next_y = (y + 1).min(height - 1);
        let r1 = &bgra[next_y * width * 4..(next_y + 1) * width * 4];
        for x in (0..width).step_by(2) {
            let next_x = (x + 1).min(width - 1);
            let b = (r0[x * 4] as i32
                + r0[next_x * 4] as i32
                + r1[x * 4] as i32
                + r1[next_x * 4] as i32)
                >> 2;
            let g = (r0[x * 4 + 1] as i32
                + r0[next_x * 4 + 1] as i32
                + r1[x * 4 + 1] as i32
                + r1[next_x * 4 + 1] as i32)
                >> 2;
            let r = (r0[x * 4 + 2] as i32
                + r0[next_x * 4 + 2] as i32
                + r1[x * 4 + 2] as i32
                + r1[next_x * 4 + 2] as i32)
                >> 2;
            let u = ((-29 * r - 99 * g + 128 * b + 128) >> 8) + 128;
            let v = ((128 * r - 116 * g - 12 * b + 128) >> 8) + 128;
            uv_row[x] = u.clamp(0, 255) as u8;
            uv_row[x + 1] = v.clamp(0, 255) as u8;
        }
    }
}

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut nalus = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let start = starts[idx].1;
        let end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if start < end {
            nalus.push(&data[start..end]);
        }
    }
    nalus
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn hardware_h264_and_hevc_encode_synthetic_nv12() {
        println!("NVENC DLL max ABI: {:?}", probe_nvenc_dll_version());
        println!("H264 encoders: {:?}", list_encoders(VideoCodecId::H264));
        println!("HEVC encoders: {:?}", list_encoders(VideoCodecId::Hevc));

        for codec in [VideoCodecId::H264, VideoCodecId::Hevc] {
            let cfg = EncoderConfig {
                codec,
                src_width: 1280,
                src_height: 720,
                out_width: 1280,
                out_height: 720,
                fps: 60,
                bitrate_kbps: 8000,
                full_range: true,
                hdr10: false,
                yuv444: false,
            };
            let mut enc = VideoEncoder::new(cfg, None, None).expect("encoder init");
            let mut nv12 = vec![128u8; 1280 * 720 * 3 / 2];
            let mut got_keyframe = false;
            let mut total_bytes = 0usize;

            let t0 = std::time::Instant::now();
            for i in 0..10u64 {
                for y in 0..720 {
                    let v = ((y + i as usize * 15) & 0xFF) as u8;
                    nv12[y * 1280..(y + 1) * 1280].fill(v);
                }
                let frames = enc.encode_nv12(&nv12, i * 16_666).unwrap();
                for f in frames {
                    total_bytes += f.data.len();
                    if f.is_keyframe {
                        got_keyframe = true;
                    }
                }
            }
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "{:?} via {} (hw={}): 10 frames in {:.2} ms ({:.2} ms/frame), total={} bytes, keyframe={}",
                codec,
                enc.encoder_name,
                enc.is_hardware,
                elapsed_ms,
                elapsed_ms / 10.0,
                total_bytes,
                got_keyframe
            );
            assert!(total_bytes > 500, "expected encoded bitstream for {:?}", codec);
            assert!(got_keyframe, "expected IDR keyframe for {:?}", codec);
        }
    }

    #[test]
    fn gpu_zero_copy_2k_hevc_benchmark() {
        unsafe {
            let mut device = None;
            let mut context = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .expect("D3D11CreateDevice failed");
            let device = device.unwrap();
            let context = context.unwrap();

            let desc = D3D11_TEXTURE2D_DESC {
                Width: 2560,
                Height: 1440,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut bgra_tex = None;
            device.CreateTexture2D(&desc, None, Some(&mut bgra_tex)).unwrap();
            let bgra_tex = bgra_tex.unwrap();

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
                yuv444: false,
            };
            let mut enc = VideoEncoder::new(cfg, Some(&device), Some(&context)).unwrap();
            let t0 = std::time::Instant::now();
            let mut encoded_count = 0usize;
            let mut total_bytes = 0usize;
            for i in 0..30u64 {
                let frames = enc.encode_d3d11_texture(&context, &bgra_tex, i * 8_333).unwrap();
                for f in frames {
                    encoded_count += 1;
                    total_bytes += f.data.len();
                }
            }
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "2K HEVC D3D11 encode ({}, zero_copy={}): {} frames in {:.2}ms ({:.2} ms/frame), {} bytes",
                enc.encoder_name,
                enc.is_zero_copy_d3d11,
                encoded_count,
                elapsed_ms,
                elapsed_ms / 30.0,
                total_bytes
            );
            assert!(encoded_count >= 25);
        }
    }
}
