//! Universal Media Foundation D3D11VA hardware decoder (`MSH264DecoderMFT` / `HEVCVideoExtension`).
//!
//! Works across Intel, AMD, and NVIDIA GPUs via `ID3D11Device` + `IMFDXGIDeviceManager`,
//! enabling `CODECAPI_AVLowLatencyMode = TRUE`, handling sync and async MFTs cleanly,
//! re-enumerating NV12 (8-bit) / P010 (10-bit HDR10) on `MF_E_TRANSFORM_STREAM_CHANGE`,
//! and copying decoded surfaces on-GPU into `D3D11_BIND_SHADER_RESOURCE` textures.

use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use lumadesk_proto::media::VideoCodecId;
use windows::core::{implement, GUID, Interface, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFAsyncCallback,
    IMFAsyncCallback_Impl, IMFAsyncResult, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager,
    IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    METransformDrainComplete, METransformHaveOutput, METransformNeedInput, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET,
    MFStartup, MFTEnumEx, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoFormat_P010, MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_NOTACCEPTING,
    MF_E_NO_MORE_TYPES, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObjectEx};
use windows_core::{ComObjectInterface, VARIANT};

use crate::decoder::{DecodedFrame, DecodedPixelFormat, DecodedSurface};

pub fn ensure_mf_initialized() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;
    }
    Ok(())
}

#[implement(IMFAsyncCallback)]
struct AsyncMftEventCallback {
    state: Arc<AsyncMftState>,
}

struct AsyncMftState {
    need_input: AtomicUsize,
    have_output: AtomicUsize,
    stream_change: AtomicBool,
    drain_complete: AtomicBool,
    wake_event: HANDLE,
}

unsafe impl Send for AsyncMftState {}
unsafe impl Sync for AsyncMftState {}

impl Drop for AsyncMftState {
    fn drop(&mut self) {
        if !self.wake_event.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.wake_event);
            }
        }
    }
}

impl IMFAsyncCallback_Impl for AsyncMftEventCallback_Impl {
    fn GetParameters(&self, _pdwflags: *mut u32, _pdwqueue: *mut u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Invoke(&self, pasyncresult: Option<&IMFAsyncResult>) -> windows::core::Result<()> {
        let Some(res) = pasyncresult else {
            return Ok(());
        };
        let state_unk = unsafe { res.GetState()? };
        let gen: IMFMediaEventGenerator = state_unk.cast()?;
        if let Ok(event) = unsafe { gen.EndGetEvent(res) } {
            if let Ok(kind) = unsafe { event.GetType() } {
                if kind == METransformNeedInput.0 as u32 {
                    self.state.need_input.fetch_add(1, Ordering::AcqRel);
                } else if kind == METransformHaveOutput.0 as u32 {
                    self.state.have_output.fetch_add(1, Ordering::AcqRel);
                } else if kind == METransformDrainComplete.0 as u32 {
                    self.state.drain_complete.store(true, Ordering::Release);
                }
            }
            unsafe {
                let _ = SetEvent(self.state.wake_event);
                let this_cb = ComObjectInterface::<IMFAsyncCallback>::as_interface_ref(self);
                let _ = gen.BeginGetEvent(&*this_cb, &gen);
            }
        }
        Ok(())
    }
}

pub struct MfD3D11Decoder {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _codec: VideoCodecId,
    transform: IMFTransform,
    _dxgi_manager: IMFDXGIDeviceManager,
    _reset_token: u32,
    is_async: bool,
    async_state: Option<Arc<AsyncMftState>>,
    _async_cb: Option<IMFAsyncCallback>,
    event_gen: Option<IMFMediaEventGenerator>,
    d3d11_aware: bool,
    prefer_hdr10: bool,
    output_format: DXGI_FORMAT,
    coded_width: u32,
    coded_height: u32,
    display_width: u32,
    display_height: u32,
    default_stride: u32,
    provides_samples: bool,
    fallback_output_size: u32,
    tex_ring: [Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>; 2],
    tex_ring_idx: usize,
    sw_buffer: Vec<u8>,
}

impl MfD3D11Decoder {
    pub fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        codec: VideoCodecId,
        width: u32,
        height: u32,
        prefer_hdr10: bool,
    ) -> Result<Self> {
        ensure_mf_initialized()?;

        let mut reset_token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        unsafe {
            MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
                .context("MFCreateDXGIDeviceManager failed")?;
        }
        let manager = manager.context("null IMFDXGIDeviceManager")?;
        unsafe {
            manager
                .ResetDevice(&device, reset_token)
                .context("IMFDXGIDeviceManager::ResetDevice failed")?;
        }

        let (transform, friendly_name) = create_decoder_transform(codec)?;
        tracing::info!(
            "Activated MF decoder `{friendly_name}` for {codec:?} ({width}x{height}, hdr10={prefer_hdr10})"
        );

        let attrs: Option<IMFAttributes> = unsafe { transform.GetAttributes().ok() };
        let is_async = attrs
            .as_ref()
            .and_then(|a| unsafe { a.GetUINT32(&MF_TRANSFORM_ASYNC).ok() })
            .is_some_and(|v| v != 0);
        if is_async {
            if let Some(a) = &attrs {
                unsafe {
                    let _ = a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }
            }
        }

        let d3d11_aware = attrs
            .as_ref()
            .and_then(|a| unsafe { a.GetUINT32(&MF_SA_D3D11_AWARE).ok() })
            .is_some_and(|v| v != 0);

        enable_low_latency(&transform, attrs.as_ref());

        // Bind D3D11 DXGI device manager BEFORE setting media types per MF D3D11VA contract.
        let mut d3d11_bound = false;
        unsafe {
            let mgr_unk_ptr = manager.as_raw() as usize;
            if transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_unk_ptr)
                .is_ok()
            {
                d3d11_bound = true;
            }
        }

        configure_input_type(&transform, codec, width, height)?;

        let output_format = configure_output_type(&transform, prefer_hdr10, None)
            .context("Failed to configure MF decoder initial output type")?;

        let (coded_w, coded_h, disp_w, disp_h, stride) =
            read_current_output_geometry(&transform, width, height);
        let (provides_samples, fallback_output_size) = read_output_stream_info(&transform);

        let (async_state, async_cb, event_gen) = if is_async {
            let gen: IMFMediaEventGenerator = transform
                .cast()
                .context("Async MFT missing IMFMediaEventGenerator")?;
            let wake_event = unsafe { CreateEventW(None, false, false, None)? };
            let state = Arc::new(AsyncMftState {
                need_input: AtomicUsize::new(0),
                have_output: AtomicUsize::new(0),
                stream_change: AtomicBool::new(false),
                drain_complete: AtomicBool::new(false),
                wake_event,
            });
            let cb: IMFAsyncCallback = AsyncMftEventCallback {
                state: state.clone(),
            }
            .into();
            unsafe {
                gen.BeginGetEvent(&cb, &gen)
                    .context("Async MFT BeginGetEvent failed")?;
            }
            (Some(state), Some(cb), Some(gen))
        } else {
            (None, None, None)
        };

        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed")?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .context("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed")?;
        }

        Ok(Self {
            device,
            context,
            _codec: codec,
            transform,
            _dxgi_manager: manager,
            _reset_token: reset_token,
            is_async,
            async_state,
            _async_cb: async_cb,
            event_gen,
            d3d11_aware: d3d11_aware || d3d11_bound,
            prefer_hdr10,
            output_format,
            coded_width: coded_w,
            coded_height: coded_h,
            display_width: disp_w,
            display_height: disp_h,
            default_stride: stride,
            provides_samples,
            fallback_output_size,
            tex_ring: [None, None],
            tex_ring_idx: 0,
            sw_buffer: Vec::new(),
        })
    }

    pub fn is_d3d11_zero_copy(&self) -> bool {
        self.d3d11_aware
    }

    pub fn decode(
        &mut self,
        annex_b: &[u8],
        pts_us: u64,
        full_range: bool,
        hdr10: bool,
    ) -> Result<Option<DecodedFrame>> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        self.prefer_hdr10 = hdr10;

        let sample = create_input_sample(annex_b, pts_us)?;

        if self.is_async {
            self.decode_async(sample, full_range, hdr10)
        } else {
            self.decode_sync(sample, full_range, hdr10)
        }
    }

    fn decode_sync(
        &mut self,
        sample: IMFSample,
        full_range: bool,
        hdr10: bool,
    ) -> Result<Option<DecodedFrame>> {
        let input_res = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        if let Err(err) = input_res {
            if err.code() == MF_E_NOTACCEPTING {
                // Drain output before retrying input.
                let _ = self.drain_sync_output()?;
                unsafe {
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .context("ProcessInput failed after drain")?;
                }
            } else {
                return Err(err).context("MF ProcessInput failed");
            }
        }

        let latest = self.drain_sync_output()?;
        self.wrap_sample_into_frame(latest, full_range, hdr10)
    }

    fn drain_sync_output(&mut self) -> Result<Option<IMFSample>> {
        let mut latest: Option<IMFSample> = None;
        for _ in 0..8 {
            match self.try_process_output_once()? {
                OutputStep::Sample(sample) => latest = Some(sample),
                OutputStep::StreamChange => {
                    self.handle_stream_change()?;
                    continue;
                }
                OutputStep::NeedMoreInput => break,
            }
        }
        Ok(latest)
    }

    fn decode_async(
        &mut self,
        sample: IMFSample,
        full_range: bool,
        hdr10: bool,
    ) -> Result<Option<DecodedFrame>> {
        let mut input_sent = false;
        let mut latest: Option<IMFSample> = None;

        // Bound wait to keep realtime path responsive while accommodating first-frame MFT init.
        for attempt in 0..32 {
            let state = self.async_state.as_ref().expect("async state").clone();

            if state.stream_change.swap(false, Ordering::AcqRel) {
                self.handle_stream_change()?;
            }

            if !input_sent && state.need_input.load(Ordering::Acquire) > 0 {
                match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                    Ok(()) => {
                        state.need_input.fetch_sub(1, Ordering::AcqRel);
                        input_sent = true;
                    }
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                    Err(e) => return Err(e).context("Async MFT ProcessInput failed"),
                }
            }

            while state.have_output.load(Ordering::Acquire) > 0 {
                match self.try_process_output_once()? {
                    OutputStep::Sample(s) => {
                        state.have_output.fetch_sub(1, Ordering::AcqRel);
                        latest = Some(s);
                    }
                    OutputStep::StreamChange => {
                        self.handle_stream_change()?;
                    }
                    OutputStep::NeedMoreInput => {
                        state.have_output.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }

            if input_sent && latest.is_some() {
                break;
            }
            if input_sent && attempt >= 4 && state.have_output.load(Ordering::Acquire) == 0 {
                // Async decoder accepted frame and has not emitted output yet (e.g., DPB priming or B-delay).
                break;
            }

            let wait_ms = if !input_sent || latest.is_none() { 15 } else { 2 };
            let r = unsafe { WaitForSingleObjectEx(state.wake_event, wait_ms, false) };
            if r != WAIT_OBJECT_0 && attempt > 10 && input_sent {
                break;
            }
        }

        self.wrap_sample_into_frame(latest, full_range, hdr10)
    }

    fn handle_stream_change(&mut self) -> Result<()> {
        let fmt = configure_output_type(&self.transform, self.prefer_hdr10, Some(self.output_format))
            .context("Failed to reconfigure MF output type on stream change")?;
        self.output_format = fmt;
        let (cw, ch, dw, dh, stride) =
            read_current_output_geometry(&self.transform, self.coded_width, self.coded_height);
        self.coded_width = cw;
        self.coded_height = ch;
        self.display_width = dw;
        self.display_height = dh;
        self.default_stride = stride;
        let (provides, size) = read_output_stream_info(&self.transform);
        self.provides_samples = provides;
        self.fallback_output_size = size;
        tracing::info!(
            "MF stream change -> {:?} coded={}x{} display={}x{} stride={}",
            self.output_format,
            cw,
            ch,
            dw,
            dh,
            stride
        );
        Ok(())
    }

    fn try_process_output_once(&mut self) -> Result<OutputStep> {
        let provided = if self.provides_samples {
            None
        } else {
            let s = unsafe { MFCreateSample()? };
            let b = unsafe { MFCreateMemoryBuffer(self.fallback_output_size.max(64 * 1024))? };
            unsafe { s.AddBuffer(&b)? };
            Some(s)
        };

        let mut output_buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(provided),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let res = unsafe { self.transform.ProcessOutput(0, &mut output_buffers, &mut status) };

        let returned_sample = unsafe { ManuallyDrop::take(&mut output_buffers[0].pSample) };
        let _events = unsafe { ManuallyDrop::take(&mut output_buffers[0].pEvents) };

        match res {
            Ok(()) => {
                if let Some(sample) = returned_sample {
                    Ok(OutputStep::Sample(sample))
                } else {
                    Ok(OutputStep::NeedMoreInput)
                }
            }
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(OutputStep::StreamChange),
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                Ok(OutputStep::NeedMoreInput)
            }
            Err(err) => Err(err).context("MF ProcessOutput failed"),
        }
    }

    fn wrap_sample_into_frame(
        &mut self,
        sample: Option<IMFSample>,
        full_range: bool,
        hdr10: bool,
    ) -> Result<Option<DecodedFrame>> {
        let Some(sample) = sample else {
            return Ok(None);
        };

        let buffer: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer()? };
        if let Ok(dxgi_buf) = buffer.cast::<IMFDXGIBuffer>() {
            let mut src_ptr: *mut c_void = ptr::null_mut();
            unsafe {
                dxgi_buf
                    .GetResource(&ID3D11Texture2D::IID, &mut src_ptr)
                    .context("IMFDXGIBuffer::GetResource failed")?;
            }
            let src_tex = unsafe { ID3D11Texture2D::from_raw(src_ptr) };
            let subresource = unsafe { dxgi_buf.GetSubresourceIndex()? };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };

            let tex_w = desc.Width.max(self.coded_width);
            let tex_h = desc.Height.max(self.coded_height);
            let dst_tex = self.acquire_srv_texture(tex_w, tex_h, desc.Format)?;
            unsafe {
                self.context.CopySubresourceRegion(
                    &dst_tex,
                    0,
                    0,
                    0,
                    0,
                    &src_tex,
                    subresource,
                    None,
                );
            }

            let pixel_fmt = if desc.Format == DXGI_FORMAT_P010 {
                DecodedPixelFormat::P010
            } else {
                DecodedPixelFormat::Nv12
            };

            return Ok(Some(DecodedFrame {
                surface: DecodedSurface::Nv12OrP010 {
                    texture: dst_tex,
                    format: pixel_fmt,
                },
                width: self.display_width.min(tex_w),
                height: self.display_height.min(tex_h),
                tex_width: tex_w,
                tex_height: tex_h,
                full_range,
                hdr10: hdr10 || pixel_fmt == DecodedPixelFormat::P010,
                yuv444: false,
                backend: "MF-D3D11",
                decode_us: 0,
            }));
        }

        // Software MFT fallback buffer path.
        let mut ptr_data: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        unsafe {
            buffer.Lock(&mut ptr_data, None, Some(&mut cur_len))?;
            if !ptr_data.is_null() && cur_len > 0 {
                let slice = std::slice::from_raw_parts(ptr_data, cur_len as usize);
                self.sw_buffer.clear();
                self.sw_buffer.extend_from_slice(slice);
            }
            let _ = buffer.Unlock();
        }
        let stride = self.default_stride.max(self.coded_width);
        Ok(Some(DecodedFrame {
            surface: DecodedSurface::CpuNv12 {
                data: self.sw_buffer.clone(),
                stride,
                tex_width: self.coded_width,
                tex_height: self.coded_height,
            },
            width: self.display_width,
            height: self.display_height,
            tex_width: self.coded_width,
            tex_height: self.coded_height,
            full_range,
            hdr10: false,
            yuv444: false,
            backend: "MF-SW",
            decode_us: 0,
        }))
    }

    fn acquire_srv_texture(
        &mut self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11Texture2D> {
        let ring_len = self.tex_ring.len();
        let idx = self.tex_ring_idx;
        self.tex_ring_idx = (idx + 1) % ring_len;
        let slot = &mut self.tex_ring[idx];

        let needs_create = match slot {
            Some((_, w, h, fmt)) => *w != width || *h != height || *fmt != format,
            None => true,
        };
        if needs_create {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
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
                    .context("CreateTexture2D for MF SRV pool failed")?;
            }
            *slot = Some((tex.context("null texture")?, width, height, format));
        }

        Ok(slot.as_ref().expect("slot initialized").0.clone())
    }
}

impl Drop for MfD3D11Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
        let _ = &self.event_gen;
    }
}

enum OutputStep {
    Sample(IMFSample),
    StreamChange,
    NeedMoreInput,
}

fn create_decoder_transform(codec: VideoCodecId) -> Result<(IMFTransform, String)> {
    if codec == VideoCodecId::H264 {
        if let Ok(mft) = unsafe {
            CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
        } {
            return Ok((mft, "MSH264DecoderMFT".to_string()));
        }
    }

    let subtype = match codec {
        VideoCodecId::H264 => MFVideoFormat_H264,
        VideoCodecId::Hevc => MFVideoFormat_HEVC,
    };
    let in_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };

    let flags = MFT_ENUM_FLAG_HARDWARE
        | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_SYNCMFT
        | MFT_ENUM_FLAG_LOCALMFT
        | MFT_ENUM_FLAG_SORTANDFILTER;

    let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&in_type),
            None,
            &mut activates_ptr,
            &mut count,
        )
        .context("MFTEnumEx failed")?;
    }

    struct CoTaskGuard(*mut Option<IMFActivate>, u32);
    impl Drop for CoTaskGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    for i in 0..self.1 as usize {
                        ptr::drop_in_place(self.0.add(i));
                    }
                    CoTaskMemFree(Some(self.0.cast()));
                }
            }
        }
    }
    let _guard = CoTaskGuard(activates_ptr, count);

    if count == 0 || activates_ptr.is_null() {
        return Err(anyhow!("No Media Foundation decoder found for {codec:?}"));
    }

    for i in 0..count as usize {
        let slot = unsafe { &*activates_ptr.add(i) };
        let Some(activate) = slot.as_ref() else {
            continue;
        };
        if let Ok(mft) = unsafe { activate.ActivateObject::<IMFTransform>() } {
            let name = read_friendly_name(activate).unwrap_or_else(|| format!("{codec:?} MFT #{i}"));
            return Ok((mft, name));
        }
    }

    Err(anyhow!("Failed to activate any MF decoder MFT for {codec:?}"))
}

fn read_friendly_name(activate: &IMFActivate) -> Option<String> {
    use windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute;
    let mut ptr: PWSTR = PWSTR::null();
    let mut len = 0u32;
    unsafe {
        if activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len)
            .is_ok()
            && !ptr.0.is_null()
        {
            let slice = std::slice::from_raw_parts(ptr.0, len as usize);
            let s = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(ptr.0.cast()));
            return Some(s);
        }
    }
    None
}

fn enable_low_latency(transform: &IMFTransform, attrs: Option<&IMFAttributes>) {
    if let Some(a) = attrs {
        unsafe {
            let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
        }
    }
    if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
        let val = VARIANT::from(true);
        unsafe {
            let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &val);
        }
    }
}

fn configure_input_type(
    transform: &IMFTransform,
    codec: VideoCodecId,
    width: u32,
    height: u32,
) -> Result<()> {
    let media_type: IMFMediaType = unsafe { MFCreateMediaType()? };
    let subtype = match codec {
        VideoCodecId::H264 => MFVideoFormat_H264,
        VideoCodecId::Hevc => MFVideoFormat_HEVC,
    };
    let frame_size = ((width as u64) << 32) | (height as u64);
    unsafe {
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        media_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform
            .SetInputType(0, &media_type, 0)
            .context("MFT SetInputType failed")?;
    }
    Ok(())
}

fn configure_output_type(
    transform: &IMFTransform,
    prefer_hdr10: bool,
    fallback_hint: Option<DXGI_FORMAT>,
) -> Result<DXGI_FORMAT> {
    let mut best_p010: Option<IMFMediaType> = None;
    let mut best_nv12: Option<IMFMediaType> = None;

    for idx in 0..64u32 {
        let media_type = match unsafe { transform.GetOutputAvailableType(0, idx) } {
            Ok(mt) => mt,
            Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
            Err(_) => break,
        };
        let Ok(subtype) = (unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        if subtype == MFVideoFormat_P010 && best_p010.is_none() {
            best_p010 = Some(media_type);
        } else if subtype == MFVideoFormat_NV12 && best_nv12.is_none() {
            best_nv12 = Some(media_type);
        }
    }

    let prefer_p010 = prefer_hdr10 || fallback_hint == Some(DXGI_FORMAT_P010);
    let candidates: [(Option<IMFMediaType>, DXGI_FORMAT); 2] = if prefer_p010 {
        [(best_p010, DXGI_FORMAT_P010), (best_nv12, DXGI_FORMAT_NV12)]
    } else {
        [(best_nv12, DXGI_FORMAT_NV12), (best_p010, DXGI_FORMAT_P010)]
    };

    for (mt_opt, fmt) in candidates {
        if let Some(mt) = mt_opt {
            if unsafe { transform.SetOutputType(0, &mt, 0) }.is_ok() {
                return Ok(fmt);
            }
        }
    }

    Err(anyhow!("MFT does not expose usable NV12 or P010 output media type"))
}

fn read_current_output_geometry(
    transform: &IMFTransform,
    fallback_w: u32,
    fallback_h: u32,
) -> (u32, u32, u32, u32, u32) {
    let Ok(mt) = (unsafe { transform.GetOutputCurrentType(0) }) else {
        return (fallback_w, fallback_h, fallback_w, fallback_h, fallback_w);
    };
    let (cw, ch) = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map(|v| (((v >> 32) as u32).max(2), (v as u32).max(2)))
        .unwrap_or((fallback_w, fallback_h));

    let mut dw = cw;
    let mut dh = ch;
    let mut area_bytes = [0u8; size_of::<MFVideoArea>()];
    if unsafe { mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area_bytes, None) }.is_ok() {
        let area: MFVideoArea = unsafe { ptr::read_unaligned(area_bytes.as_ptr().cast()) };
        if area.Area.cx > 0 && area.Area.cy > 0 {
            dw = (area.Area.cx as u32).min(cw);
            dh = (area.Area.cy as u32).min(ch);
        }
    }

    let stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .ok()
        .map(|s| (s as i32).unsigned_abs())
        .filter(|s| *s >= cw)
        .unwrap_or(cw);

    (cw, ch, dw, dh, stride)
}

fn read_output_stream_info(transform: &IMFTransform) -> (bool, u32) {
    let info = unsafe { transform.GetOutputStreamInfo(0) }.unwrap_or(MFT_OUTPUT_STREAM_INFO::default());
    let provides = (info.dwFlags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
        != 0;
    (provides, info.cbSize)
}

fn create_input_sample(annex_b: &[u8], pts_us: u64) -> Result<IMFSample> {
    let sample = unsafe { MFCreateSample()? };
    let buffer = unsafe { MFCreateMemoryBuffer(annex_b.len() as u32)? };
    let mut dst_ptr: *mut u8 = ptr::null_mut();
    unsafe {
        buffer.Lock(&mut dst_ptr, None, None)?;
        ptr::copy_nonoverlapping(annex_b.as_ptr(), dst_ptr, annex_b.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(annex_b.len() as u32)?;
        sample.AddBuffer(&buffer)?;
        let _ = sample.SetSampleTime((pts_us * 10) as i64);
    }
    Ok(sample)
}

#[allow(dead_code)]
fn _unused_guid(_g: &GUID) {}
