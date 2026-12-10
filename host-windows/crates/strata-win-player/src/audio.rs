//! Low-latency bidirectional WASAPI + pure-Rust Opus (`opus-pure`) audio engine.
//!
//! - Render (`eRender`): decodes incoming Stream 0 `OpusFrame`s via `opus_pure::OpusDecoder`
//!   and feeds shared-mode 48 kHz stereo `IAudioRenderClient` with a bounded low-latency jitter ring.
//! - Capture (`eCapture`): captures local microphone audio on demand (when user enables mic uplink),
//!   encodes 10 ms 48 kHz stereo `RestrictedLowDelay` Opus frames, and pushes them to the session uplink callback.

use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use lumadesk_audio::{downmix_frame_to_stereo, HighResTimerPeriod, StereoResampler};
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
const OPUS_FRAME_SAMPLES: usize = 480; // 10ms @ 48kHz
const PREROLL_SAMPLES: usize = (SAMPLE_RATE as usize / 1000) * 30 * CHANNELS; // 30ms = 2880 floats
const FADE_FRAMES: usize = (SAMPLE_RATE as usize / 1000) * 3; // 3ms = 144 frames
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
        let muted = self.muted.load(Ordering::Acquire);
        if frame.opus.is_empty() {
            if !muted {
                self.push_plc_frame();
            }
            return;
        }
        // Gap concealment for missing sequence packets when RED couldn't recover one
        if let Some(prev) = self.last_seq {
            let gap = frame.sequence.wrapping_sub(prev);
            if gap == 0 || gap >= (1 << 31) {
                return;
            }
            if !muted && gap > 1 && gap <= 4 {
                for _ in 0..(gap - 1) {
                    self.push_plc_frame();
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
            push_samples_bounded(&mut guard, &self.decode_scratch[..count]);
        }
    }

    fn push_plc_frame(&mut self) {
        if let Ok(samples) = self.decoder.decode(&[], OPUS_FRAME_SAMPLES, &mut self.decode_scratch) {
            let count = samples * CHANNELS;
            let mut guard = self.ring.lock().unwrap();
            push_samples_bounded(&mut guard, &self.decode_scratch[..count]);
        }
    }
}

fn push_samples_bounded(ring: &mut VecDeque<f32>, samples: &[f32]) {
    if samples.is_empty() {
        return;
    }
    let cur_len = ring.len();
    if cur_len + samples.len() > MAX_JITTER_SAMPLES {
        let excess = (cur_len + samples.len()).saturating_sub(MAX_JITTER_SAMPLES);
        // Preserve L/R stereo alignment when trimming bounded overflow, and crossfade head
        let drop_n = (excess + (excess & 1)).min(cur_len);
        ring.drain(..drop_n);
        let fade_frames = (ring.len() / CHANNELS).min(FADE_FRAMES);
        for f in 0..fade_frames {
            let gain = (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
            ring[f * CHANNELS] *= gain;
            ring[f * CHANNELS + 1] *= gain;
        }
    }
    ring.extend(samples);
}

fn drain_render_ring(
    ring: &mut VecDeque<f32>,
    out_slice: &mut [f32],
    primed: &mut bool,
    was_underrun: &mut bool,
    consec_empty_ticks: &mut u32,
    last_sample: &mut (f32, f32),
) {
    if !*primed && ring.len() >= PREROLL_SAMPLES {
        *primed = true;
        *was_underrun = true;
        *consec_empty_ticks = 0;
    }
    if !*primed {
        out_slice.fill(0.0);
        *last_sample = (0.0, 0.0);
        return;
    }

    let aligned_out = out_slice.len() & !1;
    let take = ring.len().min(aligned_out) & !1;
    if take == 0 {
        *was_underrun = true;
        *consec_empty_ticks = consec_empty_ticks.saturating_add(1);
        // Only reset primed after sustained silence (~48ms+), never on transient partial reads.
        if *consec_empty_ticks >= 12 {
            *primed = false;
        }
        let rem_frames = aligned_out / CHANNELS;
        let fade_frames = rem_frames.min(FADE_FRAMES);
        for f in 0..rem_frames {
            let idx = f * CHANNELS;
            if f < fade_frames && (last_sample.0 != 0.0 || last_sample.1 != 0.0) {
                let gain = 1.0 - (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
                out_slice[idx] = last_sample.0 * gain;
                out_slice[idx + 1] = last_sample.1 * gain;
            } else {
                out_slice[idx] = 0.0;
                out_slice[idx + 1] = 0.0;
            }
        }
        *last_sample = (0.0, 0.0);
        return;
    }

    *consec_empty_ticks = 0;
    for sample in out_slice[..take].iter_mut() {
        *sample = ring.pop_front().unwrap_or(0.0);
    }
    if *was_underrun {
        let fade_frames = (take / CHANNELS).min(FADE_FRAMES);
        for f in 0..fade_frames {
            let gain = (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
            out_slice[f * CHANNELS] *= gain;
            out_slice[f * CHANNELS + 1] *= gain;
        }
        *was_underrun = false;
    }
    *last_sample = (out_slice[take - 2], out_slice[take - 1]);

    if take < aligned_out {
        // Tail fade-out on true partial underrun, keeping `primed = true` so next packet resumes seamlessly.
        *was_underrun = true;
        let rem_frames = (aligned_out - take) / CHANNELS;
        let fade_frames = rem_frames.min(FADE_FRAMES);
        for f in 0..rem_frames {
            let idx = take + f * CHANNELS;
            if f < fade_frames && (last_sample.0 != 0.0 || last_sample.1 != 0.0) {
                let gain = 1.0 - (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
                out_slice[idx] = last_sample.0 * gain;
                out_slice[idx + 1] = last_sample.1 * gain;
            } else {
                out_slice[idx] = 0.0;
                out_slice[idx + 1] = 0.0;
            }
        }
        *last_sample = (0.0, 0.0);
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
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);

        let thread = thread::Builder::new()
            .name("strata-wasapi-mic".into())
            .spawn(move || {
                let _timer_guard = HighResTimerPeriod::new(1);
                if let Err(err) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
                    let _ = init_tx.send(Err(anyhow::anyhow!("COM init failed: {err:?}")));
                    return;
                }
                let mut init_tx = Some(init_tx);
                while !stop_t.load(Ordering::Acquire) {
                    if !en_t.load(Ordering::Acquire) {
                        if let Some(tx) = init_tx.take() {
                            let _ = tx.send(Ok(()));
                        }
                        thread::sleep(Duration::from_millis(15));
                        continue;
                    }
                    if let Err(err) = run_wasapi_mic(
                        en_t.clone(),
                        stop_t.clone(),
                        on_opus_packet.clone(),
                        &mut init_tx,
                    ) {
                        tracing::warn!("WASAPI mic capture stopped: {err:#}");
                        if let Some(tx) = init_tx.take() {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    }
                    if !stop_t.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                unsafe { CoUninitialize() };
            })
            .context("Failed to spawn WASAPI mic thread")?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                enabled: enabled_flag,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(anyhow::anyhow!("麦克风线程启动中止"))
            }
        }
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
    let _timer_guard = HighResTimerPeriod::new(1);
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
        let mut was_underrun = false;
        let mut consec_empty_ticks = 0u32;
        let mut last_sample = (0.0f32, 0.0f32);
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
                    was_underrun = false;
                    consec_empty_ticks = 0;
                    last_sample = (0.0, 0.0);
                    out_slice.fill(0.0);
                } else {
                    let mut guard = ring.lock().unwrap();
                    drain_render_ring(
                        &mut guard,
                        out_slice,
                        &mut primed,
                        &mut was_underrun,
                        &mut consec_empty_ticks,
                        &mut last_sample,
                    );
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
    init_tx: &mut Option<mpsc::SyncSender<Result<()>>>,
) -> Result<()> {
    let _timer_guard = HighResTimerPeriod::new(1);
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eCapture, eCommunications)
            .context("未检测到默认麦克风输入设备")?;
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
        let mut encoder = OpusEncoder::new(SAMPLE_RATE as i32, CHANNELS, Application::RestrictedLowDelay)
            .map_err(|e| anyhow::anyhow!("OpusEncoder::new failed: {e:?}"))?;
        encoder.bitrate_bps = 64_000;

        let mut resampler = StereoResampler::new();
        let mut temp_stereo: Vec<(f32, f32)> = Vec::new();
        let mut pcm_accum: Vec<f32> = Vec::with_capacity(OPUS_FRAME_SAMPLES * CHANNELS * 2);
        let mut pkt = vec![0u8; MAX_PACKET_BYTES];

        if let Some(tx) = init_tx.take() {
            let _ = tx.send(Ok(()));
        }

        // Start IAudioClient only while unmuted so muted state releases the mic hardware cleanly.
        client.Start()?;
        while !stop.load(Ordering::Acquire) && enabled.load(Ordering::Acquire) {
            loop {
                if capture.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut pdata = ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                capture.GetBuffer(&mut pdata, &mut num_frames, &mut flags, None, None)?;
                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || pdata.is_null() {
                    temp_stereo.clear();
                    temp_stereo.resize(num_frames as usize, (0.0, 0.0));
                    resampler.resample_stereo(&temp_stereo, capture_rate, SAMPLE_RATE, |l, r| {
                        pcm_accum.push(l);
                        pcm_accum.push(r);
                    });
                } else {
                    append_converted_mic_samples(
                        pdata,
                        num_frames as usize,
                        capture_rate,
                        capture_channels as usize,
                        sample_bytes,
                        is_float,
                        &mut resampler,
                        &mut temp_stereo,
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
            thread::sleep(Duration::from_millis(4));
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
    resampler: &mut StereoResampler,
    temp_stereo: &mut Vec<(f32, f32)>,
    out: &mut Vec<f32>,
) {
    if frames == 0 || src_channels == 0 || sample_bytes == 0 {
        return;
    }
    let bits = (sample_bytes * 8) as u16;
    let frame_bytes = src_channels * sample_bytes;
    let pcm = std::slice::from_raw_parts(pdata, frames * frame_bytes);
    temp_stereo.clear();
    temp_stereo.reserve(frames);
    for frame in pcm.chunks_exact(frame_bytes) {
        temp_stereo.push(downmix_frame_to_stereo(frame, src_channels, bits, is_float));
    }
    resampler.resample_stereo(temp_stereo, src_rate.max(8_000), SAMPLE_RATE, |l, r| {
        out.push(l);
        out.push(r);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_ring_hysteresis_keeps_primed_on_partial_read_and_applies_3ms_fades() {
        let mut ring = VecDeque::new();
        let mut primed = false;
        let mut was_underrun = false;
        let mut consec_empty = 0u32;
        let mut last_sample = (0.0f32, 0.0f32);

        // Pre-roll requires PREROLL_SAMPLES (30ms = 2880 floats)
        ring.extend(std::iter::repeat_n(0.5f32, 1920));
        let mut out = vec![0.0f32; 960];
        drain_render_ring(
            &mut ring,
            &mut out,
            &mut primed,
            &mut was_underrun,
            &mut consec_empty,
            &mut last_sample,
        );
        assert!(!primed);
        assert!(out.iter().all(|&s| s == 0.0));

        // Reach 30ms pre-roll (total 2880 floats) -> primes and fades in over 3ms (144 frames)
        ring.extend(std::iter::repeat_n(0.5f32, 960));
        let mut out2 = vec![0.0f32; 2400]; // larger than 2880 once partial next
        drain_render_ring(
            &mut ring,
            &mut out2,
            &mut primed,
            &mut was_underrun,
            &mut consec_empty,
            &mut last_sample,
        );
        assert!(primed);
        assert!(out2[0] < 0.5 && out2[0] > 0.0, "expected smooth fade-in start");
        assert!((out2[FADE_FRAMES * 2 + 2] - 0.5).abs() < 1e-4);

        // Next tick asks for MORE than remaining 480 floats: previously reset `primed = false`!
        let mut out3 = vec![0.0f32; 1200];
        drain_render_ring(
            &mut ring,
            &mut out3,
            &mut primed,
            &mut was_underrun,
            &mut consec_empty,
            &mut last_sample,
        );
        assert!(primed, "partial read must NOT reset primed hysteresis");
        assert!((out3[0] - 0.5).abs() < 1e-4);
        assert!(out3[480] > 0.0 && out3[480] < 0.5, "tail should smoothly fade out");
    }

    #[test]
    fn opus_plc_10ms_and_mic_restricted_low_delay_64kbps_work() {
        let mut enc = OpusEncoder::new(SAMPLE_RATE as i32, CHANNELS, Application::RestrictedLowDelay).unwrap();
        enc.bitrate_bps = 64_000;
        let pcm: Vec<f32> = (0..OPUS_FRAME_SAMPLES)
            .flat_map(|i| {
                let s = (i as f32 * 0.05).sin() * 0.4;
                [s, -s]
            })
            .collect();
        let mut pkt = [0u8; MAX_PACKET_BYTES];
        let n = enc.encode(&pcm, OPUS_FRAME_SAMPLES, &mut pkt).unwrap();
        assert!(n > 0);

        let mut ap = AudioPlayback {
            ring: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JITTER_SAMPLES))),
            decoder: OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS).unwrap(),
            decode_scratch: vec![0.0f32; MAX_PACKET_SAMPLES * CHANNELS],
            muted: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            last_seq: None,
        };
        ap.push_opus_frame(&OpusFrame {
            sequence: 0,
            timestamp_48khz: 0,
            opus: pkt[..n].to_vec(),
        });
        assert_eq!(ap.ring.lock().unwrap().len(), OPUS_FRAME_SAMPLES * CHANNELS);

        // Missing sequence 1 triggers 10ms Opus PLC before decoding seq 2!
        ap.push_opus_frame(&OpusFrame {
            sequence: 2,
            timestamp_48khz: 960,
            opus: pkt[..n].to_vec(),
        });
        assert_eq!(ap.ring.lock().unwrap().len(), 3 * OPUS_FRAME_SAMPLES * CHANNELS);
    }
}
