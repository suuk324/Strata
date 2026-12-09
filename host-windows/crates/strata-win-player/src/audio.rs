//! Low-latency bidirectional WASAPI + pure-Rust Opus (`opus-pure`) audio engine.
//!
//! - Render (`eRender`): decodes incoming Stream 0 `OpusFrame`s via `opus_pure::OpusDecoder`
//!   and feeds shared-mode 48 kHz stereo `IAudioRenderClient` with a bounded low-latency jitter ring.
//! - Capture (`eCapture`): captures local microphone audio on demand (when user enables mic uplink),
//!   encodes 20 ms 48 kHz stereo Opus frames, and pushes them to the session uplink callback.

use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use opus_pure::{Application, OpusDecoder, OpusEncoder, MAX_PACKET_BYTES, MAX_PACKET_SAMPLES};
use strata_core::v5::session::OpusFrame;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eRender, IAudioCaptureClient, IAudioClient,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const OPUS_FRAME_SAMPLES: usize = 960; // 20ms @ 48kHz
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const MAX_JITTER_SAMPLES: usize = (SAMPLE_RATE as usize / 1000) * 80 * CHANNELS; // 80ms cap

pub struct AudioPlayback {
    ring: Arc<Mutex<VecDeque<f32>>>,
    decoder: OpusDecoder,
    decode_scratch: Vec<f32>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    last_seq: Option<u64>,
}

impl AudioPlayback {
    pub fn start(muted: bool) -> Result<Self> {
        let decoder = OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS)
            .map_err(|e| anyhow::anyhow!("OpusDecoder::new failed: {e:?}"))?;
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JITTER_SAMPLES)));
        let muted_flag = Arc::new(AtomicBool::new(muted));
        let stop = Arc::new(AtomicBool::new(false));

        let ring_t = ring.clone();
        let muted_t = muted_flag.clone();
        let stop_t = stop.clone();

        let thread = thread::Builder::new()
            .name("strata-wasapi-render".into())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                while !stop_t.load(Ordering::Acquire) {
                    if let Err(err) = run_wasapi_render(ring_t.clone(), muted_t.clone(), stop_t.clone()) {
                        tracing::warn!("WASAPI render restarting: {err:#}");
                    }
                    if !stop_t.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                unsafe { CoUninitialize() };
            })
            .context("Failed to spawn WASAPI render thread")?;

        Ok(Self {
            ring,
            decoder,
            decode_scratch: vec![0.0f32; MAX_PACKET_SAMPLES * CHANNELS],
            muted: muted_flag,
            stop,
            thread: Some(thread),
            last_seq: None,
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
        if muted {
            self.ring.lock().unwrap().clear();
        }
    }

    pub fn push_opus_frame(&mut self, frame: &OpusFrame) {
        if frame.opus.is_empty() {
            return;
        }
        let muted = self.muted.load(Ordering::Acquire);
        // Gap concealment for missing sequence packets when RED couldn't recover one
        if let Some(prev) = self.last_seq {
            let gap = frame.sequence.wrapping_sub(prev);
            if gap == 0 || gap >= (1 << 31) {
                return;
            }
            if !muted && gap > 1 && gap <= 4 {
                for _ in 0..(gap - 1) {
                    self.push_silence_or_fade();
                }
            }
        }
        self.last_seq = Some(frame.sequence);

        if let Ok(samples) = self.decoder.decode(
            &frame.opus,
            MAX_PACKET_SAMPLES,
            &mut self.decode_scratch,
        ) {
            if muted {
                return;
            }
            let count = samples * CHANNELS;
            let mut guard = self.ring.lock().unwrap();
            let cur_len = guard.len();
            if cur_len + count > MAX_JITTER_SAMPLES {
                let overflow = (cur_len + count) - MAX_JITTER_SAMPLES;
                guard.drain(..overflow.min(cur_len));
            }
            guard.extend(&self.decode_scratch[..count]);
        }
    }

    fn push_silence_or_fade(&self) {
        let mut guard = self.ring.lock().unwrap();
        let count = OPUS_FRAME_SAMPLES * CHANNELS;
        if guard.len() + count <= MAX_JITTER_SAMPLES {
            guard.extend(std::iter::repeat_n(0.0f32, count));
        }
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct MicCapture {
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicCapture {
    pub fn start(
        enabled: bool,
        on_opus_packet: Arc<dyn Fn(&[u8]) + Send + Sync>,
    ) -> Result<Self> {
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let en_t = enabled_flag.clone();
        let stop_t = stop.clone();

        let thread = thread::Builder::new()
            .name("strata-wasapi-mic".into())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                while !stop_t.load(Ordering::Acquire) {
                    if let Err(err) = run_wasapi_mic(en_t.clone(), stop_t.clone(), on_opus_packet.clone()) {
                        tracing::warn!("WASAPI mic capture restarting: {err:#}");
                    }
                    if !stop_t.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                unsafe { CoUninitialize() };
            })
            .context("Failed to spawn WASAPI mic thread")?;

        Ok(Self {
            enabled: enabled_flag,
            stop,
            thread: Some(thread),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn pcm_f32_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * (CHANNELS as u32) * 4,
        nBlockAlign: (CHANNELS as u16) * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn run_wasapi_render(
    ring: Arc<Mutex<VecDeque<f32>>>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = pcm_f32_format();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            250_000, // 25ms shared ring
            0,
            &fmt,
            None,
        )?;
        let buffer_frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;

        let mut primed = false;
        while !stop.load(Ordering::Acquire) {
            let padding = client.GetCurrentPadding()?;
            let avail = buffer_frames.saturating_sub(padding);
            if avail >= 160 {
                let ptr = render.GetBuffer(avail)?;
                let out_slice =
                    std::slice::from_raw_parts_mut(ptr as *mut f32, (avail as usize) * CHANNELS);
                let is_muted = muted.load(Ordering::Acquire);
                if is_muted {
                    primed = false;
                    out_slice.fill(0.0);
                } else {
                    let mut guard = ring.lock().unwrap();
                    primed |= guard.len() >= OPUS_FRAME_SAMPLES * CHANNELS;
                    let take = if primed { guard.len().min(out_slice.len()) } else { 0 };
                    primed &= take == out_slice.len();
                    for sample in out_slice[..take].iter_mut() {
                        *sample = guard.pop_front().unwrap_or(0.0);
                    }
                    out_slice[take..].fill(0.0);
                }
                let flags = if is_muted {
                    AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                } else {
                    0
                };
                render.ReleaseBuffer(avail, flags)?;
            }
            thread::sleep(Duration::from_millis(4));
        }

        let _ = client.Stop();
    }
    Ok(())
}

fn run_wasapi_mic(
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    on_opus_packet: Arc<dyn Fn(&[u8]) + Send + Sync>,
) -> Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

        let fmt = pcm_f32_format();
        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            300_000,
            0,
            &fmt,
            None,
        );
        let (capture_rate, capture_channels, sample_bytes, is_float) = if init_res.is_ok() {
            (SAMPLE_RATE, CHANNELS as u16, 4, true)
        } else {
            let mix_ptr = client.GetMixFormat()?;
            let mix = ptr::read_unaligned(mix_ptr);
            let is_float = mix.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                || (mix.wFormatTag == 0xfffe && mix.cbSize >= 22 && {
                    let ext = ptr::read_unaligned(mix_ptr.cast::<WAVEFORMATEXTENSIBLE>());
                    let format = ext.SubFormat;
                    format == windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
                });
            let initialized = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 300_000, 0, mix_ptr, None);
            CoTaskMemFree(Some(mix_ptr.cast()));
            initialized?;
            (mix.nSamplesPerSec, mix.nChannels, usize::from(mix.wBitsPerSample / 8), is_float)
        };

        let capture: IAudioCaptureClient = client.GetService()?;
        let mut encoder = OpusEncoder::new(SAMPLE_RATE as i32, CHANNELS, Application::Audio)
            .map_err(|e| anyhow::anyhow!("OpusEncoder::new failed: {e:?}"))?;
        encoder.bitrate_bps = 48_000;

        let mut pcm_accum: Vec<f32> = Vec::with_capacity(OPUS_FRAME_SAMPLES * CHANNELS * 2);
        let mut pkt = vec![0u8; MAX_PACKET_BYTES];

        client.Start()?;
        while !stop.load(Ordering::Acquire) {
            if !enabled.load(Ordering::Acquire) {
                pcm_accum.clear();
                // Drain buffer so old audio doesn't burst on unmute
                while let Ok(n) = capture.GetNextPacketSize() {
                    if n == 0 {
                        break;
                    }
                    let mut pdata = ptr::null_mut();
                    let mut num_frames = 0u32;
                    let mut flags = 0u32;
                    if capture
                        .GetBuffer(&mut pdata, &mut num_frames, &mut flags, None, None)
                        .is_ok()
                    {
                        let _ = capture.ReleaseBuffer(num_frames);
                    } else {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(20));
                continue;
            }

            loop {
                if capture.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut pdata = ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                capture.GetBuffer(&mut pdata, &mut num_frames, &mut flags, None, None)?;
                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || pdata.is_null() {
                    let count = ((num_frames as u64 * SAMPLE_RATE as u64) / capture_rate.max(1) as u64)
                        as usize
                        * CHANNELS;
                    pcm_accum.extend(std::iter::repeat_n(0.0f32, count));
                } else {
                    append_converted_mic_samples(
                        pdata,
                        num_frames as usize,
                        capture_rate,
                        capture_channels as usize,
                        sample_bytes,
                        is_float,
                        &mut pcm_accum,
                    );
                }
                let _ = capture.ReleaseBuffer(num_frames);
            }

            let block_len = OPUS_FRAME_SAMPLES * CHANNELS;
            while pcm_accum.len() >= block_len {
                let frame = &pcm_accum[..block_len];
                if let Ok(n) = encoder.encode(frame, OPUS_FRAME_SAMPLES, &mut pkt) {
                    on_opus_packet(&pkt[..n]);
                }
                pcm_accum.drain(..block_len);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = client.Stop();
    }
    Ok(())
}

unsafe fn append_converted_mic_samples(
    pdata: *mut u8,
    frames: usize,
    src_rate: u32,
    src_channels: usize,
    sample_bytes: usize,
    is_float: bool,
    out: &mut Vec<f32>,
) {
    if frames == 0 || src_channels == 0 {
        return;
    }
    let pcm = std::slice::from_raw_parts(pdata, frames * src_channels * sample_bytes);
    let read_sample = |frame: usize, channel: usize| -> f32 {
        let offset = (frame * src_channels + channel) * sample_bytes;
        lumadesk_audio::pcm_sample(&pcm[offset..offset + sample_bytes], is_float)
    };

    if src_rate == SAMPLE_RATE {
        for f in 0..frames {
            let l = read_sample(f, 0);
            let r = if src_channels >= 2 {
                read_sample(f, 1)
            } else {
                l
            };
            out.push(l);
            out.push(r);
        }
    } else {
        let out_frames = ((frames as u64 * SAMPLE_RATE as u64) / src_rate.max(1) as u64) as usize;
        for of in 0..out_frames.max(1) {
            let sf = (of * frames / out_frames.max(1)).min(frames - 1);
            let l = read_sample(sf, 0);
            let r = if src_channels >= 2 {
                read_sample(sf, 1)
            } else {
                l
            };
            out.push(l);
            out.push(r);
        }
    }
}
