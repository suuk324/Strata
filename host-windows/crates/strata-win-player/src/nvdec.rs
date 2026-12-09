//! Runtime dynamic NVIDIA NVDEC (`nvcuvid.dll` + `nvcuda.dll`) GPU hardware decoder.
//!
//! Zero compile-time CUDA SDK dependencies. Primarily unlocks native 4:4:4 (8-bit and 10-bit)
//! decoding and VRAM-to-VRAM CUDA-D3D11 texture copies; cleanly returns `Err` when NVIDIA
//! libraries or 4:4:4 capabilities are unavailable so caller falls back to 4:2:0 MF D3D11VA.

use std::collections::VecDeque;
use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::Arc;

use anyhow::{anyhow, bail, ensure, Context, Result};
use lumadesk_proto::media::VideoCodecId;
use windows::core::{w, Interface, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::decoder::{DecodedFrame, DecodedPixelFormat, DecodedSurface};

const CUDA_SUCCESS: i32 = 0;
const CU_MEMORYTYPE_DEVICE: u32 = 2;
const CU_MEMORYTYPE_ARRAY: u32 = 3;
const CU_GRAPHICS_REGISTER_FLAGS_NONE: u32 = 0;

const CUDA_VIDEO_CODEC_H264: u32 = 4;
const CUDA_VIDEO_CODEC_HEVC: u32 = 8;

const CUDA_VIDEO_CHROMA_420: u32 = 1;
const CUDA_VIDEO_CHROMA_444: u32 = 3;

const CUDA_VIDEO_SURFACE_NV12: u32 = 0;
const CUDA_VIDEO_SURFACE_P016: u32 = 1;
const CUDA_VIDEO_SURFACE_YUV444: u32 = 2;
const CUDA_VIDEO_SURFACE_YUV444_16BIT: u32 = 3;

const CUDA_VIDEO_CREATE_PREFER_CUVID: u32 = 1;
const CUDA_VIDEO_DEINTERLACE_WEAVE: u32 = 0;

const CUVID_PKT_TIMESTAMP: u32 = 0x02;
const CUVID_PKT_ENDOFPICTURE: u32 = 0x08;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ShortRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct IntRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FrameRate {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct IntRatio {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct VideoSignalDescription {
    flags: u8,
    color_primaries: u8,
    transfer_characteristics: u8,
    matrix_coefficients: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct CuvidVideoFormat {
    codec: u32,
    frame_rate: FrameRate,
    progressive_sequence: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    min_num_decode_surfaces: u8,
    coded_width: u32,
    coded_height: u32,
    display_area: IntRect,
    chroma_format: u32,
    bitrate: u32,
    display_aspect_ratio: IntRatio,
    video_signal_description: VideoSignalDescription,
    seqhdr_data_length: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct CuvidParserDispInfo {
    picture_index: i32,
    progressive_frame: i32,
    top_field_first: i32,
    repeat_first_field: i32,
    timestamp: i64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CuvidDecodeCaps {
    codec_type: u32,
    chroma_format: u32,
    bit_depth_minus8: u32,
    reserved1: [u32; 3],
    is_supported: u8,
    num_nvdecs: u8,
    output_format_mask: u16,
    max_width: u32,
    max_height: u32,
    max_mb_count: u32,
    min_width: u16,
    min_height: u16,
    is_histogram_supported: u8,
    counter_bit_depth: u8,
    max_histogram_bins: u16,
    reserved3: [u32; 10],
}

#[repr(C)]
struct CuvidDecodeCreateInfo {
    ul_width: u32,
    ul_height: u32,
    ul_num_decode_surfaces: u32,
    codec_type: u32,
    chroma_format: u32,
    ul_creation_flags: u32,
    bit_depth_minus8: u32,
    ul_intra_decode_only: u32,
    ul_max_width: u32,
    ul_max_height: u32,
    reserved1: u32,
    display_area: ShortRect,
    output_format: u32,
    deinterlace_mode: u32,
    ul_target_width: u32,
    ul_target_height: u32,
    ul_num_output_surfaces: u32,
    vid_lock: *mut c_void,
    target_rect: ShortRect,
    reserved2: [u32; 5],
}

impl Default for CuvidDecodeCreateInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct CuvidParserParams {
    codec_type: u32,
    ul_max_num_decode_surfaces: u32,
    ul_clock_rate: u32,
    ul_error_threshold: u32,
    ul_max_display_delay: u32,
    annexb_flags: u32,
    u_reserved1: [u32; 4],
    p_user_data: *mut c_void,
    pfn_sequence_callback: Option<unsafe extern "system" fn(*mut c_void, *mut CuvidVideoFormat) -> i32>,
    pfn_decode_picture: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>,
    pfn_display_picture: Option<unsafe extern "system" fn(*mut c_void, *mut CuvidParserDispInfo) -> i32>,
    pfn_get_operating_point: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>,
    pfn_get_sei_msg: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>,
    pv_reserved2: [*mut c_void; 5],
    p_ext_video_info: *mut c_void,
}

impl Default for CuvidParserParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct CuvidSourceDataPacket {
    flags: u32,
    payload_size: u32,
    payload: *const u8,
    timestamp: i64,
}

#[repr(C)]
struct CuvidProcParams {
    progressive_frame: i32,
    second_field: i32,
    top_field_first: i32,
    unpaired_field: i32,
    reserved_flags: u32,
    reserved_zero: u32,
    raw_input_dptr: u64,
    raw_input_pitch: u32,
    raw_input_format: u32,
    raw_output_dptr: u64,
    raw_output_pitch: u32,
    reserved1: u32,
    output_stream: *mut c_void,
    reserved: [u32; 46],
    reserved2: [*mut c_void; 2],
}

impl Default for CuvidProcParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct CudaMemcpy2D {
    src_x_in_bytes: usize,
    src_y: usize,
    src_memory_type: u32,
    src_host: *const c_void,
    src_device: u64,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x_in_bytes: usize,
    dst_y: usize,
    dst_memory_type: u32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width_in_bytes: usize,
    height: usize,
}

impl Default for CudaMemcpy2D {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

struct NvApi {
    cuda_mod: HMODULE,
    cuvid_mod: HMODULE,
    cu_init: unsafe extern "system" fn(u32) -> i32,
    cu_d3d11_get_device: unsafe extern "system" fn(*mut i32, *mut c_void) -> i32,
    cu_ctx_create: unsafe extern "system" fn(*mut *mut c_void, u32, i32) -> i32,
    cu_ctx_destroy: unsafe extern "system" fn(*mut c_void) -> i32,
    cu_ctx_push_current: unsafe extern "system" fn(*mut c_void) -> i32,
    cu_ctx_pop_current: unsafe extern "system" fn(*mut *mut c_void) -> i32,
    cu_graphics_d3d11_register_resource:
        unsafe extern "system" fn(*mut *mut c_void, *mut c_void, u32) -> i32,
    cu_graphics_unregister_resource: unsafe extern "system" fn(*mut c_void) -> i32,
    cu_graphics_map_resources: unsafe extern "system" fn(u32, *mut *mut c_void, *mut c_void) -> i32,
    cu_graphics_unmap_resources:
        unsafe extern "system" fn(u32, *mut *mut c_void, *mut c_void) -> i32,
    cu_graphics_subresource_get_mapped_array:
        unsafe extern "system" fn(*mut *mut c_void, *mut c_void, u32, u32) -> i32,
    cu_memcpy_2d: unsafe extern "system" fn(*const CudaMemcpy2D) -> i32,

    cuvid_get_decoder_caps: unsafe extern "system" fn(*mut CuvidDecodeCaps) -> i32,
    cuvid_create_video_parser:
        unsafe extern "system" fn(*mut *mut c_void, *mut CuvidParserParams) -> i32,
    cuvid_destroy_video_parser: unsafe extern "system" fn(*mut c_void) -> i32,
    cuvid_parse_video_data:
        unsafe extern "system" fn(*mut c_void, *mut CuvidSourceDataPacket) -> i32,
    cuvid_create_decoder:
        unsafe extern "system" fn(*mut *mut c_void, *mut CuvidDecodeCreateInfo) -> i32,
    cuvid_destroy_decoder: unsafe extern "system" fn(*mut c_void) -> i32,
    cuvid_decode_picture: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    cuvid_map_video_frame64:
        unsafe extern "system" fn(*mut c_void, i32, *mut u64, *mut u32, *mut CuvidProcParams) -> i32,
    cuvid_unmap_video_frame64: unsafe extern "system" fn(*mut c_void, u64) -> i32,
}

unsafe impl Send for NvApi {}
unsafe impl Sync for NvApi {}

impl Drop for NvApi {
    fn drop(&mut self) {
        unsafe {
            if !self.cuvid_mod.is_invalid() {
                let _ = FreeLibrary(self.cuvid_mod);
            }
            if !self.cuda_mod.is_invalid() {
                let _ = FreeLibrary(self.cuda_mod);
            }
        }
    }
}

unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T> {
    let cstr = CStr::from_bytes_with_nul(name).expect("NUL-terminated symbol");
    let proc = GetProcAddress(module, PCSTR(cstr.as_ptr().cast()))
        .ok_or_else(|| anyhow!("Missing NV symbol {}", cstr.to_string_lossy()))?;
    Ok(std::mem::transmute_copy(&proc))
}

impl NvApi {
    fn load() -> Result<Self> {
        unsafe {
            let cuda_mod = LoadLibraryW(w!("nvcuda.dll")).context("nvcuda.dll not found")?;
            let cuvid_mod = match LoadLibraryW(w!("nvcuvid.dll")) {
                Ok(m) => m,
                Err(e) => {
                    let _ = FreeLibrary(cuda_mod);
                    return Err(e).context("nvcuvid.dll not found");
                }
            };

            let load_all = || -> Result<Self> {
                Ok(Self {
                    cuda_mod,
                    cuvid_mod,
                    cu_init: load_sym(cuda_mod, b"cuInit\0")?,
                    cu_d3d11_get_device: load_sym(cuda_mod, b"cuD3D11GetDevice\0")?,
                    cu_ctx_create: load_sym(cuda_mod, b"cuCtxCreate_v2\0")?,
                    cu_ctx_destroy: load_sym(cuda_mod, b"cuCtxDestroy_v2\0")?,
                    cu_ctx_push_current: load_sym(cuda_mod, b"cuCtxPushCurrent_v2\0")?,
                    cu_ctx_pop_current: load_sym(cuda_mod, b"cuCtxPopCurrent_v2\0")?,
                    cu_graphics_d3d11_register_resource: load_sym(
                        cuda_mod,
                        b"cuGraphicsD3D11RegisterResource\0",
                    )?,
                    cu_graphics_unregister_resource: load_sym(
                        cuda_mod,
                        b"cuGraphicsUnregisterResource\0",
                    )?,
                    cu_graphics_map_resources: load_sym(cuda_mod, b"cuGraphicsMapResources\0")?,
                    cu_graphics_unmap_resources: load_sym(
                        cuda_mod,
                        b"cuGraphicsUnmapResources\0",
                    )?,
                    cu_graphics_subresource_get_mapped_array: load_sym(
                        cuda_mod,
                        b"cuGraphicsSubResourceGetMappedArray\0",
                    )?,
                    cu_memcpy_2d: load_sym(cuda_mod, b"cuMemcpy2D_v2\0")?,
                    cuvid_get_decoder_caps: load_sym(cuvid_mod, b"cuvidGetDecoderCaps\0")?,
                    cuvid_create_video_parser: load_sym(
                        cuvid_mod,
                        b"cuvidCreateVideoParser\0",
                    )?,
                    cuvid_destroy_video_parser: load_sym(
                        cuvid_mod,
                        b"cuvidDestroyVideoParser\0",
                    )?,
                    cuvid_parse_video_data: load_sym(cuvid_mod, b"cuvidParseVideoData\0")?,
                    cuvid_create_decoder: load_sym(cuvid_mod, b"cuvidCreateDecoder\0")?,
                    cuvid_destroy_decoder: load_sym(cuvid_mod, b"cuvidDestroyDecoder\0")?,
                    cuvid_decode_picture: load_sym(cuvid_mod, b"cuvidDecodePicture\0")?,
                    cuvid_map_video_frame64: load_sym(cuvid_mod, b"cuvidMapVideoFrame64\0")?,
                    cuvid_unmap_video_frame64: load_sym(
                        cuvid_mod,
                        b"cuvidUnmapVideoFrame64\0",
                    )?,
                })
            };

            match load_all() {
                Ok(api) => Ok(api),
                Err(e) => {
                    let _ = FreeLibrary(cuvid_mod);
                    let _ = FreeLibrary(cuda_mod);
                    Err(e)
                }
            }
        }
    }
}

struct RegisteredPlane {
    texture: ID3D11Texture2D,
    cu_res: *mut c_void,
    width: u32,
    height: u32,
    dxgi_format: DXGI_FORMAT,
}

struct ParserState {
    api: *const NvApi,
    decoder: *mut c_void,
    surface_format: u32,
    coded_width: u32,
    coded_height: u32,
    display_width: u32,
    display_height: u32,
    bit_depth_minus8: u8,
    chroma_format: u32,
    full_range_from_vui: Option<bool>,
    last_error: Option<String>,
    ready_frames: VecDeque<CuvidParserDispInfo>,
}

pub struct NvdecDecoder {
    device: ID3D11Device,
    _context: ID3D11DeviceContext,
    api: Arc<NvApi>,
    cu_ctx: *mut c_void,
    parser: *mut c_void,
    state: Box<ParserState>,
    planes: [Option<RegisteredPlane>; 3],
}

unsafe impl Send for NvdecDecoder {}

impl NvdecDecoder {
    pub fn probe_capabilities(
        device: &ID3D11Device,
        codec: VideoCodecId,
        yuv444: bool,
        hdr10: bool,
    ) -> Result<bool> {
        let api = NvApi::load()?;
        unsafe {
            ensure!((api.cu_init)(0) == CUDA_SUCCESS, "cuInit failed");
        }
        let dxgi_dev: IDXGIDevice = device.cast()?;
        let adapter: IDXGIAdapter = unsafe { dxgi_dev.GetAdapter()? };
        let mut cu_dev = 0i32;
        let dev_rc = unsafe { (api.cu_d3d11_get_device)(&mut cu_dev, adapter.as_raw()) };
        if dev_rc != CUDA_SUCCESS {
            return Ok(false);
        }
        let mut cu_ctx: *mut c_void = ptr::null_mut();
        let ctx_rc = unsafe { (api.cu_ctx_create)(&mut cu_ctx, 0, cu_dev) };
        if ctx_rc != CUDA_SUCCESS || cu_ctx.is_null() {
            return Ok(false);
        }

        let mut caps = CuvidDecodeCaps {
            codec_type: codec_to_cu(codec),
            chroma_format: if yuv444 {
                CUDA_VIDEO_CHROMA_444
            } else {
                CUDA_VIDEO_CHROMA_420
            },
            bit_depth_minus8: if hdr10 { 2 } else { 0 },
            ..Default::default()
        };
        let rc = unsafe { (api.cuvid_get_decoder_caps)(&mut caps) };
        unsafe {
            let mut popped = ptr::null_mut();
            let _ = (api.cu_ctx_pop_current)(&mut popped);
            let _ = (api.cu_ctx_destroy)(cu_ctx);
        }
        if rc != CUDA_SUCCESS {
            tracing::warn!("cuvidGetDecoderCaps failed with rc={rc}");
            return Ok(false);
        }
        Ok(caps.is_supported != 0)
    }

    pub fn try_new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        codec: VideoCodecId,
        width: u32,
        height: u32,
        hdr10: bool,
        yuv444: bool,
    ) -> Result<Self> {
        let api = Arc::new(NvApi::load()?);
        unsafe {
            let rc = (api.cu_init)(0);
            ensure!(rc == CUDA_SUCCESS, "cuInit failed: {rc}");
        }

        let dxgi_dev: IDXGIDevice = device.cast().context("ID3D11Device -> IDXGIDevice")?;
        let adapter: IDXGIAdapter = unsafe { dxgi_dev.GetAdapter()? };
        let mut cu_dev = 0i32;
        unsafe {
            let rc = (api.cu_d3d11_get_device)(&mut cu_dev, adapter.as_raw());
            ensure!(
                rc == CUDA_SUCCESS,
                "Active D3D11 adapter is not NVIDIA CUDA-capable (rc={rc})"
            );
        }

        let mut cu_ctx: *mut c_void = ptr::null_mut();
        unsafe {
            let rc = (api.cu_ctx_create)(&mut cu_ctx, 0, cu_dev);
            ensure!(rc == CUDA_SUCCESS && !cu_ctx.is_null(), "cuCtxCreate failed: {rc}");
            // Pop initial current ctx pushed by cuCtxCreate so thread state remains balanced.
            let mut popped: *mut c_void = ptr::null_mut();
            let _ = (api.cu_ctx_pop_current)(&mut popped);
        }

        let api_for_drop = Arc::clone(&api);
        let res = (|| -> Result<Self> {
            let _ctx_guard = CudaCtxGuard::push(Arc::clone(&api), cu_ctx)?;
            let mut caps = CuvidDecodeCaps {
                codec_type: codec_to_cu(codec),
                chroma_format: if yuv444 {
                    CUDA_VIDEO_CHROMA_444
                } else {
                    CUDA_VIDEO_CHROMA_420
                },
                bit_depth_minus8: if hdr10 { 2 } else { 0 },
                ..Default::default()
            };
            let rc = unsafe { (api.cuvid_get_decoder_caps)(&mut caps) };
            ensure!(
                rc == CUDA_SUCCESS && caps.is_supported != 0,
                "NVDEC hardware does not support {codec:?} yuv444={yuv444} hdr10={hdr10} (rc={rc}, sup={})",
                caps.is_supported
            );

            let api_ptr: *const NvApi = &*api;
            let mut state = Box::new(ParserState {
                api: api_ptr,
                decoder: ptr::null_mut(),
                surface_format: if yuv444 {
                    if hdr10 {
                        CUDA_VIDEO_SURFACE_YUV444_16BIT
                    } else {
                        CUDA_VIDEO_SURFACE_YUV444
                    }
                } else if hdr10 {
                    CUDA_VIDEO_SURFACE_P016
                } else {
                    CUDA_VIDEO_SURFACE_NV12
                },
                coded_width: width,
                coded_height: height,
                display_width: width,
                display_height: height,
                bit_depth_minus8: if hdr10 { 2 } else { 0 },
                chroma_format: caps.chroma_format,
                full_range_from_vui: None,
                last_error: None,
                ready_frames: VecDeque::with_capacity(4),
            });

            let mut params = CuvidParserParams::default();
            params.codec_type = codec_to_cu(codec);
            params.ul_max_num_decode_surfaces = 16;
            params.ul_clock_rate = 1_000_000;
            params.ul_error_threshold = 100;
            params.ul_max_display_delay = 0;
            params.p_user_data = (&mut *state as *mut ParserState).cast();
            params.pfn_sequence_callback = Some(nvdec_sequence_cb);
            params.pfn_decode_picture = Some(nvdec_decode_cb);
            params.pfn_display_picture = Some(nvdec_display_cb);

            let mut parser: *mut c_void = ptr::null_mut();
            let prc = unsafe { (api.cuvid_create_video_parser)(&mut parser, &mut params) };
            ensure!(
                prc == CUDA_SUCCESS && !parser.is_null(),
                "cuvidCreateVideoParser failed: {prc}"
            );

            Ok(Self {
                device,
                _context: context,
                api,
                cu_ctx,
                parser,
                state,
                planes: [None, None, None],
            })
        })();

        if res.is_err() {
            unsafe {
                let _ = (api_for_drop.cu_ctx_destroy)(cu_ctx);
            }
        }
        res
    }

    pub fn decode(
        &mut self,
        annex_b: &[u8],
        pts_us: u64,
        full_range: bool,
        hdr10: bool,
        yuv444: bool,
    ) -> Result<Option<DecodedFrame>> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        let _ctx_guard = CudaCtxGuard::push(Arc::clone(&self.api), self.cu_ctx)?;

        let mut pkt = CuvidSourceDataPacket {
            flags: CUVID_PKT_TIMESTAMP | CUVID_PKT_ENDOFPICTURE,
            payload_size: annex_b.len() as u32,
            payload: annex_b.as_ptr(),
            timestamp: pts_us as i64,
        };
        let rc = unsafe { (self.api.cuvid_parse_video_data)(self.parser, &mut pkt) };
        if rc != CUDA_SUCCESS {
            let extra = self.state.last_error.take().unwrap_or_default();
            bail!("cuvidParseVideoData failed ({rc}): {extra}");
        }
        if let Some(err) = self.state.last_error.take() {
            bail!("NVDEC parser callback failed: {err}");
        }

        let mut latest: Option<CuvidParserDispInfo> = None;
        while let Some(disp) = self.state.ready_frames.pop_front() {
            latest = Some(disp);
        }
        let Some(disp) = latest else {
            return Ok(None);
        };
        if self.state.decoder.is_null() {
            return Ok(None);
        }

        let mut vpp = CuvidProcParams {
            progressive_frame: disp.progressive_frame,
            top_field_first: disp.top_field_first,
            second_field: 0,
            unpaired_field: i32::from(disp.repeat_first_field < 0),
            ..Default::default()
        };
        let mut dev_ptr = 0u64;
        let mut pitch = 0u32;
        let mrc = unsafe {
            (self.api.cuvid_map_video_frame64)(
                self.state.decoder,
                disp.picture_index,
                &mut dev_ptr,
                &mut pitch,
                &mut vpp,
            )
        };
        ensure!(mrc == CUDA_SUCCESS && dev_ptr != 0, "cuvidMapVideoFrame64 failed: {mrc}");

        struct MapGuard {
            api: Arc<NvApi>,
            dec: *mut c_void,
            dev_ptr: u64,
        }
        impl Drop for MapGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = (self.api.cuvid_unmap_video_frame64)(self.dec, self.dev_ptr);
                }
            }
        }
        let _map_guard = MapGuard {
            api: Arc::clone(&self.api),
            dec: self.state.decoder,
            dev_ptr,
        };

        let w = self.state.display_width.max(2);
        let h = self.state.display_height.max(2);
        let coded_h = self.state.coded_height.max(h);
        let coded_w = self.state.coded_width.max(w);

        let effective_yuv444 = yuv444
            && matches!(
                self.state.surface_format,
                CUDA_VIDEO_SURFACE_YUV444 | CUDA_VIDEO_SURFACE_YUV444_16BIT
            );
        let is_16bit = matches!(
            self.state.surface_format,
            CUDA_VIDEO_SURFACE_P016 | CUDA_VIDEO_SURFACE_YUV444_16BIT
        );

        let effective_full_range = self.state.full_range_from_vui.unwrap_or(full_range);

        if effective_yuv444 {
            let elem_bytes = if is_16bit { 2 } else { 1 };
            let dxgi_fmt = if is_16bit {
                DXGI_FORMAT_R16_UNORM
            } else {
                DXGI_FORMAT_R8_UNORM
            };
            let pixel_fmt = if is_16bit {
                DecodedPixelFormat::Yuv444P10
            } else {
                DecodedPixelFormat::Yuv444
            };

            self.ensure_registered_plane(0, coded_w, coded_h, dxgi_fmt)?;
            self.ensure_registered_plane(1, coded_w, coded_h, dxgi_fmt)?;
            self.ensure_registered_plane(2, coded_w, coded_h, dxgi_fmt)?;

            for plane_idx in 0..3usize {
                let plane_src = dev_ptr + (pitch as u64) * (coded_h as u64) * (plane_idx as u64);
                let cu_res = self.planes[plane_idx].as_ref().unwrap().cu_res;
                copy_cuda_plane_to_d3d11(
                    &self.api,
                    cu_res,
                    plane_src,
                    pitch as usize,
                    (coded_w as usize) * elem_bytes,
                    coded_h as usize,
                )?;
            }

            return Ok(Some(DecodedFrame {
                surface: DecodedSurface::Yuv444Planes {
                    y: self.planes[0].as_ref().unwrap().texture.clone(),
                    u: self.planes[1].as_ref().unwrap().texture.clone(),
                    v: self.planes[2].as_ref().unwrap().texture.clone(),
                    format: pixel_fmt,
                },
                width: w,
                height: h,
                tex_width: coded_w,
                tex_height: coded_h,
                full_range: effective_full_range,
                hdr10: hdr10 || is_16bit,
                yuv444: true,
                backend: "NVDEC-444",
                decode_us: 0,
            }));
        }

        // 4:2:0 fallback inside NVDEC (e.g. when stream negotiated 4:2:0): upload Y + UV into 2 planes
        // or copy directly into NV12/P010 shader texture.
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R8G8_UNORM,
        };
        let elem_bytes = if is_16bit { 2 } else { 1 };
        let y_fmt = if is_16bit {
            DXGI_FORMAT_R16_UNORM
        } else {
            DXGI_FORMAT_R8_UNORM
        };
        let uv_fmt = if is_16bit {
            DXGI_FORMAT_R16G16_UNORM
        } else {
            DXGI_FORMAT_R8G8_UNORM
        };
        self.ensure_registered_plane(0, coded_w, coded_h, y_fmt)?;
        self.ensure_registered_plane(1, coded_w.div_ceil(2), coded_h.div_ceil(2), uv_fmt)?;
        copy_cuda_plane_to_d3d11(
            &self.api,
            self.planes[0].as_ref().unwrap().cu_res,
            dev_ptr,
            pitch as usize,
            (coded_w as usize) * elem_bytes,
            coded_h as usize,
        )?;
        let uv_src = dev_ptr + (pitch as u64) * (coded_h as u64);
        copy_cuda_plane_to_d3d11(
            &self.api,
            self.planes[1].as_ref().unwrap().cu_res,
            uv_src,
            pitch as usize,
            ((coded_w.div_ceil(2)) as usize) * elem_bytes * 2,
            (coded_h.div_ceil(2)) as usize,
        )?;

        // Reuse Yuv444Planes? Wait: for 4:2:0, let's pack UV or return Yuv444Planes only for 444;
        // even simpler, NVDEC 4:2:0 maps cleanly into Yuv444-style or dedicated Y + UV pair, OR register NV12 texture!
        // Note: DXGI_FORMAT_NV12 does not allow CUarray linear subresource 1 reliably across all drivers,
        // whereas separate R8_UNORM Y + R8G8_UNORM UV planes ALWAYS map cleanly!
        // Expose via Nv12OrP010? Wait: MF already handles 4:2:0 zero-copy NV12/P010, and we can also support
        // separate Y/UV textures in renderer or register NV12 directly. Let's support Y + UV here via Nv12Planes!
        Ok(Some(DecodedFrame {
            surface: DecodedSurface::Yuv420Planes {
                y: self.planes[0].as_ref().unwrap().texture.clone(),
                uv: self.planes[1].as_ref().unwrap().texture.clone(),
                format: if is_16bit {
                    DecodedPixelFormat::P010
                } else {
                    DecodedPixelFormat::Nv12
                },
            },
            width: w,
            height: h,
            tex_width: coded_w,
            tex_height: coded_h,
            full_range: effective_full_range,
            hdr10: hdr10 || is_16bit,
            yuv444: false,
            backend: "NVDEC-D3D11",
            decode_us: 0,
        }))
    }

    fn ensure_registered_plane(
        &mut self,
        slot_idx: usize,
        width: u32,
        height: u32,
        dxgi_format: DXGI_FORMAT,
    ) -> Result<()> {
        let recreate = match &self.planes[slot_idx] {
            Some(p) => p.width != width || p.height != height || p.dxgi_format != dxgi_format,
            None => true,
        };
        if !recreate {
            return Ok(());
        }

        if let Some(old) = self.planes[slot_idx].take() {
            unsafe {
                let _ = (self.api.cu_graphics_unregister_resource)(old.cu_res);
            }
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: dxgi_fmt_valid(dxgi_format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D for NVDEC plane failed")?;
        }
        let tex = tex.context("null D3D11 texture")?;
        let mut cu_res: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            (self.api.cu_graphics_d3d11_register_resource)(
                &mut cu_res,
                tex.as_raw(),
                CU_GRAPHICS_REGISTER_FLAGS_NONE,
            )
        };
        ensure!(
            rc == CUDA_SUCCESS && !cu_res.is_null(),
            "cuGraphicsD3D11RegisterResource failed: {rc}"
        );

        self.planes[slot_idx] = Some(RegisteredPlane {
            texture: tex,
            cu_res,
            width,
            height,
            dxgi_format,
        });
        Ok(())
    }
}

impl Drop for NvdecDecoder {
    fn drop(&mut self) {
        if let Ok(_guard) = CudaCtxGuard::push(Arc::clone(&self.api), self.cu_ctx) {
            for plane in &mut self.planes {
                if let Some(p) = plane.take() {
                    unsafe {
                        let _ = (self.api.cu_graphics_unregister_resource)(p.cu_res);
                    }
                }
            }
            if !self.state.decoder.is_null() {
                unsafe {
                    let _ = (self.api.cuvid_destroy_decoder)(self.state.decoder);
                }
                self.state.decoder = ptr::null_mut();
            }
            if !self.parser.is_null() {
                unsafe {
                    let _ = (self.api.cuvid_destroy_video_parser)(self.parser);
                }
                self.parser = ptr::null_mut();
            }
        }
        if !self.cu_ctx.is_null() {
            unsafe {
                let _ = (self.api.cu_ctx_destroy)(self.cu_ctx);
            }
            self.cu_ctx = ptr::null_mut();
        }
    }
}

struct CudaCtxGuard {
    api: Arc<NvApi>,
}

impl CudaCtxGuard {
    fn push(api: Arc<NvApi>, ctx: *mut c_void) -> Result<Self> {
        let rc = unsafe { (api.cu_ctx_push_current)(ctx) };
        ensure!(rc == CUDA_SUCCESS, "cuCtxPushCurrent failed: {rc}");
        Ok(Self { api })
    }
}

impl Drop for CudaCtxGuard {
    fn drop(&mut self) {
        let mut popped: *mut c_void = ptr::null_mut();
        unsafe {
            let _ = (self.api.cu_ctx_pop_current)(&mut popped);
        }
    }
}

fn copy_cuda_plane_to_d3d11(
    api: &NvApi,
    mut cu_res: *mut c_void,
    src_device: u64,
    src_pitch: usize,
    width_in_bytes: usize,
    height: usize,
) -> Result<()> {
    let rc = unsafe { (api.cu_graphics_map_resources)(1, &mut cu_res, ptr::null_mut()) };
    ensure!(rc == CUDA_SUCCESS, "cuGraphicsMapResources failed: {rc}");

    struct Unmap<'a>(&'a NvApi, *mut c_void);
    impl<'a> Drop for Unmap<'a> {
        fn drop(&mut self) {
            let mut r = self.1;
            unsafe {
                let _ = (self.0.cu_graphics_unmap_resources)(1, &mut r, ptr::null_mut());
            }
        }
    }
    let _unmap = Unmap(api, cu_res);

    let mut dst_array: *mut c_void = ptr::null_mut();
    let rc = unsafe {
        (api.cu_graphics_subresource_get_mapped_array)(&mut dst_array, cu_res, 0, 0)
    };
    ensure!(
        rc == CUDA_SUCCESS && !dst_array.is_null(),
        "cuGraphicsSubResourceGetMappedArray failed: {rc}"
    );

    let cpy = CudaMemcpy2D {
        src_memory_type: CU_MEMORYTYPE_DEVICE,
        src_device,
        src_pitch,
        dst_memory_type: CU_MEMORYTYPE_ARRAY,
        dst_array,
        width_in_bytes,
        height,
        ..Default::default()
    };
    let rc = unsafe { (api.cu_memcpy_2d)(&cpy) };
    ensure!(rc == CUDA_SUCCESS, "cuMemcpy2D_v2 failed: {rc}");
    Ok(())
}

unsafe extern "system" fn nvdec_sequence_cb(
    user_data: *mut c_void,
    fmt_ptr: *mut CuvidVideoFormat,
) -> i32 {
    if user_data.is_null() || fmt_ptr.is_null() {
        return 0;
    }
    let state = &mut *user_data.cast::<ParserState>();
    let fmt = &*fmt_ptr;
    let api = &*state.api;

    let min_surfaces = (fmt.min_num_decode_surfaces as u32).max(8);

    let mut caps = CuvidDecodeCaps {
        codec_type: fmt.codec,
        chroma_format: fmt.chroma_format,
        bit_depth_minus8: fmt.bit_depth_luma_minus8 as u32,
        ..Default::default()
    };
    if (api.cuvid_get_decoder_caps)(&mut caps) != CUDA_SUCCESS || caps.is_supported == 0 {
        state.last_error = Some(format!(
            "Unsupported CUVIDEOFORMAT codec={} chroma={} depth={}",
            fmt.codec,
            fmt.chroma_format,
            8 + fmt.bit_depth_luma_minus8
        ));
        return 0;
    }

    let output_format = if fmt.chroma_format == CUDA_VIDEO_CHROMA_444 {
        if fmt.bit_depth_luma_minus8 > 0
            && (caps.output_format_mask & (1 << CUDA_VIDEO_SURFACE_YUV444_16BIT)) != 0
        {
            CUDA_VIDEO_SURFACE_YUV444_16BIT
        } else {
            CUDA_VIDEO_SURFACE_YUV444
        }
    } else if fmt.bit_depth_luma_minus8 > 0
        && (caps.output_format_mask & (1 << CUDA_VIDEO_SURFACE_P016)) != 0
    {
        CUDA_VIDEO_SURFACE_P016
    } else {
        CUDA_VIDEO_SURFACE_NV12
    };

    let disp_w = (fmt.display_area.right - fmt.display_area.left)
        .max(0) as u32;
    let disp_h = (fmt.display_area.bottom - fmt.display_area.top)
        .max(0) as u32;
    let target_w = if disp_w > 0 { disp_w } else { fmt.coded_width };
    let target_h = if disp_h > 0 { disp_h } else { fmt.coded_height };

    state.ready_frames.clear();
    if !state.decoder.is_null() {
        let _ = (api.cuvid_destroy_decoder)(state.decoder);
        state.decoder = ptr::null_mut();
    }

    let mut dci = CuvidDecodeCreateInfo {
        ul_width: fmt.coded_width,
        ul_height: fmt.coded_height,
        ul_num_decode_surfaces: min_surfaces.max(12),
        codec_type: fmt.codec,
        chroma_format: fmt.chroma_format,
        ul_creation_flags: CUDA_VIDEO_CREATE_PREFER_CUVID,
        bit_depth_minus8: fmt.bit_depth_luma_minus8 as u32,
        ul_intra_decode_only: 0,
        ul_max_width: fmt.coded_width,
        ul_max_height: fmt.coded_height,
        display_area: ShortRect {
            left: fmt.display_area.left as i16,
            top: fmt.display_area.top as i16,
            right: (fmt.display_area.right as i16).max(fmt.coded_width as i16),
            bottom: (fmt.display_area.bottom as i16).max(fmt.coded_height as i16),
        },
        output_format,
        deinterlace_mode: CUDA_VIDEO_DEINTERLACE_WEAVE,
        ul_target_width: fmt.coded_width,
        ul_target_height: fmt.coded_height,
        ul_num_output_surfaces: 2,
        ..Default::default()
    };
    if disp_w > 0 && disp_h > 0 {
        dci.display_area = ShortRect {
            left: fmt.display_area.left as i16,
            top: fmt.display_area.top as i16,
            right: fmt.display_area.right as i16,
            bottom: fmt.display_area.bottom as i16,
        };
    }

    let rc = (api.cuvid_create_decoder)(&mut state.decoder, &mut dci);
    if rc != CUDA_SUCCESS || state.decoder.is_null() {
        state.last_error = Some(format!("cuvidCreateDecoder failed: {rc}"));
        return 0;
    }

    state.surface_format = output_format;
    state.coded_width = fmt.coded_width;
    state.coded_height = fmt.coded_height;
    state.display_width = target_w;
    state.display_height = target_h;
    state.bit_depth_minus8 = fmt.bit_depth_luma_minus8;
    state.chroma_format = fmt.chroma_format;
    // Bit 3 (`0x08`) is video_full_range_flag in video_format:3 + video_full_range_flag:1.
    let full_range_vui = (fmt.video_signal_description.flags & 0x08) != 0;
    state.full_range_from_vui = Some(full_range_vui);

    min_surfaces as i32
}

unsafe extern "system" fn nvdec_decode_cb(
    user_data: *mut c_void,
    pic_params: *mut c_void,
) -> i32 {
    if user_data.is_null() || pic_params.is_null() {
        return 0;
    }
    let state = &mut *user_data.cast::<ParserState>();
    if state.decoder.is_null() {
        state.last_error = Some("cuvidDecodePicture called before sequence init".into());
        return 0;
    }
    let api = &*state.api;
    let rc = (api.cuvid_decode_picture)(state.decoder, pic_params);
    if rc != CUDA_SUCCESS {
        state.last_error = Some(format!("cuvidDecodePicture failed: {rc}"));
        return 0;
    }
    1
}

unsafe extern "system" fn nvdec_display_cb(
    user_data: *mut c_void,
    disp_info: *mut CuvidParserDispInfo,
) -> i32 {
    if user_data.is_null() {
        return 0;
    }
    if disp_info.is_null() {
        return 1;
    }
    let state = &mut *user_data.cast::<ParserState>();
    state.ready_frames.push_back(*disp_info);
    1
}

fn codec_to_cu(codec: VideoCodecId) -> u32 {
    match codec {
        VideoCodecId::H264 => CUDA_VIDEO_CODEC_H264,
        VideoCodecId::Hevc => CUDA_VIDEO_CODEC_HEVC,
    }
}

fn dxgi_fmt_valid(f: DXGI_FORMAT) -> DXGI_FORMAT {
    f
}
