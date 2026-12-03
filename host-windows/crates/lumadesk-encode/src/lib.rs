//! Ultra-low-latency Windows Media Foundation Hardware Video Encoder (H.264 / HEVC).
//! Automatically prefers GPU Hardware MFTs (NVIDIA NVENC / Intel QSV / AMD AMF)
//! and supports GPU D3D11 VideoProcessor BGRA->NV12 scaling + conversion.

use std::collections::VecDeque;
use std::sync::Once;

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::media::VideoCodecId;
use tracing::{debug, info, warn};
use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFStartup,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, METransformHaveOutput, METransformNeedInput,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NONE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFMediaType_Video,
    MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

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
// Rate control enum value: eAVEncCommonRateControlMode_LowDelayVBR = 4, CBR = 0
const RATE_CONTROL_LOW_DELAY_VBR: u32 = 4;

static MF_INIT: Once = Once::new();

pub fn init_media_foundation() {
    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    });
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
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub timestamp_us: u64,
}

/// GPU D3D11 VideoProcessor BGRA -> NV12 converter & scaler.
struct GpuNv12Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    nv12_rt: ID3D11Texture2D,
    nv12_staging: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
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
            let mut nv12_rt = None;
            device.CreateTexture2D(&rt_desc, None, Some(&mut nv12_rt))?;
            let nv12_rt = nv12_rt.unwrap();

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..rt_desc
            };
            let mut nv12_staging = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut nv12_staging))?;
            let nv12_staging = nv12_staging.unwrap();

            let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV {
                        MipSlice: 0,
                    },
                },
            };
            let mut output_view = None;
            video_device.CreateVideoProcessorOutputView(
                &nv12_rt,
                &enumerator,
                &ov_desc,
                Some(&mut output_view),
            )?;
            let output_view = output_view.unwrap();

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
                nv12_rt,
                nv12_staging,
                output_view,
                out_width: out_w,
                out_height: out_h,
            })
        }
    }

    fn convert_to_nv12_bytes(
        &self,
        context: &ID3D11DeviceContext,
        bgra_tex: &ID3D11Texture2D,
        dst_nv12: &mut Vec<u8>,
    ) -> Result<()> {
        unsafe {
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
            self.video_device.CreateVideoProcessorInputView(
                bgra_tex,
                &self.enumerator,
                &iv_desc,
                Some(&mut input_view),
            )?;
            let input_view = input_view.unwrap();

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            }];
            let blt_res = self
                .video_context
                .VideoProcessorBlt(&self.processor, &self.output_view, 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt_res?;

            context.CopyResource(&self.nv12_staging, &self.nv12_rt);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.nv12_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            let w = self.out_width as usize;
            let h = self.out_height as usize;
            let pitch = mapped.RowPitch as usize;
            let y_size = w * h;
            let uv_size = w * (h / 2);
            dst_nv12.resize(y_size + uv_size, 0);

            let src_base = mapped.pData as *const u8;
            // Copy Y plane
            for row in 0..h {
                let s = std::slice::from_raw_parts(src_base.add(row * pitch), w);
                dst_nv12[row * w..(row + 1) * w].copy_from_slice(s);
            }
            // Copy interleaved UV plane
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

/// Lists available Media Foundation video encoder names for a given codec.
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
        (MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false),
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
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    is_async: bool,
    mft_provides_samples: bool,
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
        init_media_foundation();
        // Ensure even dimensions for NV12
        let mut cfg = config;
        cfg.out_width = (cfg.out_width.max(320)) & !1;
        cfg.out_height = (cfg.out_height.max(240)) & !1;

        let subtype = match cfg.codec {
            VideoCodecId::H264 => MFVideoFormat_H264,
            VideoCodecId::Hevc => MFVideoFormat_HEVC,
        };

        let (mft, encoder_name, is_hardware) = Self::create_best_mft(subtype)?;
        info!(
            "Selected {:?} encoder: {} (hardware={}) {}x{} @{}fps {}kbps",
            cfg.codec,
            encoder_name,
            is_hardware,
            cfg.out_width,
            cfg.out_height,
            cfg.fps,
            cfg.bitrate_kbps
        );

        unsafe {
            // Check and unlock async MFT if required (most hardware MFTs are async)
            let mut is_async = false;
            if let Ok(attrs) = mft.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .context("Failed to unlock async MFT")?;
                    is_async = true;
                }
            }

            let codec_api: Option<ICodecAPI> = mft.cast().ok();
            Self::configure_codec_api(codec_api.as_ref(), cfg.bitrate_kbps, cfg.fps);

            // Configure Output Type first (required by MF video encoders)
            let out_type: IMFMediaType = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.out_width, cfg.out_height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
            if cfg.codec == VideoCodecId::H264 {
                // High profile = 100, Main = 77
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 77);
            }
            mft.SetOutputType(0, &out_type, 0)
                .context("MFT SetOutputType failed")?;

            // Configure Input Type (NV12)
            let in_type: IMFMediaType = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.out_width, cfg.out_height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps, 1))?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
            mft.SetInputType(0, &in_type, 0)
                .context("MFT SetInputType failed")?;

            let out_stream_info = mft.GetOutputStreamInfo(0)?;
            let mft_provides_samples =
                (out_stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let output_buf_size = out_stream_info.cbSize.max(cfg.out_width * cfg.out_height);

            // Re-apply low-latency CodecAPI knobs after media types are negotiated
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
                    ) {
                        Ok(conv) => {
                            info!("GPU D3D11 VideoProcessor BGRA->NV12 enabled");
                            Some(conv)
                        }
                        Err(e) => {
                            warn!("GPU VideoProcessor unavailable ({e}), falling back to CPU NV12");
                            None
                        }
                    }
                }
                _ => None,
            };

            Ok(Self {
                config: cfg,
                encoder_name,
                is_hardware,
                mft,
                event_gen,
                codec_api,
                is_async,
                mft_provides_samples,
                output_buf_size,
                gpu_converter,
                nv12_buf: Vec::new(),
                frame_index: 0,
                pending_outputs: VecDeque::new(),
                cached_param_sets: Vec::new(),
            })
        }
    }

    fn create_best_mft(subtype: GUID) -> Result<(IMFTransform, String, bool)> {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };

        // 1. Prefer Hardware MFTs (NVENC first if available, then Intel QSV / AMD AMF)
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
                // Sort preference: NVIDIA NVENC > Intel QSV > others
                let mut candidates: Vec<(usize, String)> = slice
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| a.as_ref().map(|act| (i, get_friendly_name(act))))
                    .collect();
                candidates.sort_by_key(|(_, name)| {
                    let u = name.to_uppercase();
                    if u.contains("NVIDIA") || u.contains("NVENC") {
                        0
                    } else if u.contains("INTEL") || u.contains("QSV") {
                        1
                    } else if u.contains("AMD") {
                        2
                    } else {
                        3
                    }
                });

                for (idx, name) in candidates {
                    if let Some(act) = &slice[idx] {
                        if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                            CoTaskMemFree(Some(activates as *const _));
                            return Ok((mft, name, true));
                        }
                    }
                }
                CoTaskMemFree(Some(activates as *const _));
            }

            // 2. Fallback to software MFT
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
                        CoTaskMemFree(Some(sw_activates as *const _));
                        return Ok((mft, name, false));
                    }
                }
                CoTaskMemFree(Some(sw_activates as *const _));
            }
        }

        Err(anyhow!("No suitable Media Foundation encoder found for codec"))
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

            let v_speed = VARIANT::from(25u32); // lean towards speed for low latency
            let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, &v_speed);
        }
    }

    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        self.config.bitrate_kbps = bitrate_kbps.clamp(1000, 150_000);
        if let Some(ref api) = self.codec_api {
            unsafe {
                let v = VARIANT::from(self.config.bitrate_kbps.saturating_mul(1000));
                let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &v);
            }
        }
    }

    pub fn force_keyframe(&self) {
        if let Some(ref api) = self.codec_api {
            unsafe {
                let v = VARIANT::from(1u32);
                let _ = api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &v);
            }
        }
    }

    /// Encodes a GPU BGRA D3D11 texture (converted to NV12 on GPU via VideoProcessor).
    pub fn encode_d3d11_texture(
        &mut self,
        context: &ID3D11DeviceContext,
        bgra_tex: &ID3D11Texture2D,
        timestamp_us: u64,
    ) -> Result<Vec<EncodedFrame>> {
        if let Some(ref conv) = self.gpu_converter {
            conv.convert_to_nv12_bytes(context, bgra_tex, &mut self.nv12_buf)?;
            let buf = std::mem::take(&mut self.nv12_buf);
            let res = self.encode_nv12(&buf, timestamp_us);
            self.nv12_buf = buf;
            return res;
        }
        Err(anyhow!("GPU VideoProcessor converter not initialized"))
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

        let mut fed_input = false;
        // Loop until we feed this input and collect at least one output (or bounded iterations for initial priming).
        for _ in 0..12 {
            let event = unsafe { ev_gen.GetEvent(MF_EVENT_FLAG_NONE)? };
            let ev_type = unsafe { event.GetType()? };

            if ev_type == METransformNeedInput.0 as u32 {
                if !fed_input {
                    unsafe {
                        self.mft.ProcessInput(0, &sample, 0)?;
                    }
                    fed_input = true;
                    // On very first frames some encoders need 1-2 inputs before first output.
                    if self.frame_index <= 2 {
                        break;
                    }
                } else {
                    // Encoder asked for another input before producing output; return now.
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
        unsafe {
            self.mft.ProcessInput(0, &sample, 0)?;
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
            let res = self.mft.ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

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
                    if let Ok(new_type) = self.mft.GetOutputAvailableType(0, 0) {
                        let _ = self.mft.SetOutputType(0, &new_type, 0);
                    }
                    Ok(None)
                }
                Err(e) => Err(anyhow!("MFT ProcessOutput failed: {e}")),
            }
        }
    }

    /// Inspects Annex-B NALUs, caches SPS/PPS/VPS, and ensures every IDR keyframe carries them.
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
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

/// CPU BGRA -> NV12 converter (BT.709) fallback if GPU VideoProcessor is unavailable.
pub fn bgra_to_nv12_cpu(bgra: &[u8], width: usize, height: usize, out_nv12: &mut Vec<u8>) {
    let y_size = width * height;
    let uv_size = width * (height / 2);
    out_nv12.resize(y_size + uv_size, 0);

    for y in 0..height {
        let row_bgra = &bgra[y * width * 4..(y + 1) * width * 4];
        let row_y = &mut out_nv12[y * width..(y + 1) * width];
        for x in 0..width {
            let b = row_bgra[x * 4] as i32;
            let g = row_bgra[x * 4 + 1] as i32;
            let r = row_bgra[x * 4 + 2] as i32;
            let luma = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            row_y[x] = luma.clamp(16, 235) as u8;
        }
    }

    for y in (0..height).step_by(2) {
        let uv_row = &mut out_nv12[y_size + (y / 2) * width..y_size + (y / 2 + 1) * width];
        let r0 = &bgra[y * width * 4..(y + 1) * width * 4];
        let r1 = &bgra[(y + 1) * width * 4..(y + 2) * width * 4];
        for x in (0..width).step_by(2) {
            let b = (r0[x * 4] as i32
                + r0[(x + 1) * 4] as i32
                + r1[x * 4] as i32
                + r1[(x + 1) * 4] as i32)
                >> 2;
            let g = (r0[x * 4 + 1] as i32
                + r0[(x + 1) * 4 + 1] as i32
                + r1[x * 4 + 1] as i32
                + r1[(x + 1) * 4 + 1] as i32)
                >> 2;
            let r = (r0[x * 4 + 2] as i32
                + r0[(x + 1) * 4 + 2] as i32
                + r1[x * 4 + 2] as i32
                + r1[(x + 1) * 4 + 2] as i32)
                >> 2;
            let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            uv_row[x] = u.clamp(16, 240) as u8;
            uv_row[x + 1] = v.clamp(16, 240) as u8;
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

    #[test]
    fn hardware_h264_and_hevc_encode_synthetic_nv12() {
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
            };
            let mut enc = VideoEncoder::new(cfg, None, None).expect("encoder init");
            let mut nv12 = vec![128u8; 1280 * 720 * 3 / 2];
            let mut got_keyframe = false;
            let mut total_bytes = 0usize;

            let t0 = std::time::Instant::now();
            for i in 0..10u64 {
                // Draw moving gradient in Y plane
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
}
