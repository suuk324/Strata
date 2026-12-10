//! Windows WASAPI system audio loopback capture (with Win10/11 Process Loopback self-exclusion
//! to prevent microphone echo loops), real virtual-mic WASAPI renderer, and IPolicyConfig routing.
//! Outputs clean 48kHz stereo S16LE PCM chunks (10ms = 480 frames per chunk).

pub mod mic_render;
pub mod mute;
pub mod opus_enc;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tracing::{info, warn};
use windows::core::{implement, Interface, GUID, HRESULT, PROPVARIANT};
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IAgileObject, IAgileObject_Impl, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::GetCurrentProcessId;

const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u8 = 2;
pub const CHUNK_FRAMES: usize = 480; // 10ms @ 48kHz

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

/// RAII guard for Win32 `timeBeginPeriod` / `timeEndPeriod` to eliminate 15.6ms timer jitter
/// on WASAPI capture and render threads.
pub struct HighResTimerPeriod {
    period_ms: u32,
    active: bool,
}

impl HighResTimerPeriod {
    pub fn new(period_ms: u32) -> Self {
        let active = unsafe { timeBeginPeriod(period_ms) == 0 };
        Self { period_ms, active }
    }
}

impl Drop for HighResTimerPeriod {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = timeEndPeriod(self.period_ms);
            }
        }
    }
}

/// Converts a single interleaved WASAPI PCM frame (mono, stereo, quad, 5.1, or 7.1) to stereo f32.
pub fn downmix_frame_to_stereo(frame: &[u8], channels: usize, bits: u16, is_float: bool) -> (f32, f32) {
    let bps = usize::from(bits / 8);
    if channels == 0 || bps == 0 || frame.len() < channels * bps {
        return (0.0, 0.0);
    }
    let ch = |idx: usize| -> f32 {
        pcm_sample(&frame[idx * bps..(idx + 1) * bps], is_float)
    };
    match channels {
        1 => {
            let m = ch(0);
            (m, m)
        }
        2 => (ch(0), ch(1)),
        4 => {
            // Quad: FL, FR, BL, BR
            let l = ch(0) + 0.7071 * ch(2);
            let r = ch(1) + 0.7071 * ch(3);
            (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
        }
        5 => {
            // 5.0: FL, FR, FC, SL, SR
            let fc = 0.7071 * ch(2);
            let l = ch(0) + fc + 0.7071 * ch(3);
            let r = ch(1) + fc + 0.7071 * ch(4);
            (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
        }
        6 | 7 => {
            // 5.1: FL(0), FR(1), FC(2), LFE(3), BL/SL(4), BR/SR(5)
            let fc = 0.7071 * ch(2);
            let l = ch(0) + fc + 0.7071 * ch(4);
            let r = ch(1) + fc + 0.7071 * ch(5);
            (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
        }
        n => {
            // 7.1+: FL(0), FR(1), FC(2), LFE(3), BL(4), BR(5), SL(6), SR(7)
            let fc = 0.7071 * ch(2);
            let mut l = ch(0) + fc;
            let mut r = ch(1) + fc;
            let mut idx = 4;
            while idx + 1 < n {
                l += 0.5 * ch(idx);
                r += 0.5 * ch(idx + 1);
                idx += 2;
            }
            (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
        }
    }
}

/// Stateful stereo linear resampler that preserves both fractional phase and the boundary sample
/// (`prev`) across consecutive WASAPI packets to avoid zero-order hold clicks.
#[derive(Debug, Clone, Default)]
pub struct StereoResampler {
    prev: (f32, f32),
    has_prev: bool,
    pos: f64,
}

impl StereoResampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.prev = (0.0, 0.0);
        self.has_prev = false;
        self.pos = 0.0;
    }

    pub fn resample_stereo<F>(
        &mut self,
        input: &[(f32, f32)],
        src_rate: u32,
        dst_rate: u32,
        mut emit: F,
    ) where
        F: FnMut(f32, f32),
    {
        if input.is_empty() || src_rate == 0 || dst_rate == 0 {
            return;
        }
        if src_rate == dst_rate {
            self.prev = *input.last().unwrap();
            self.has_prev = true;
            self.pos = 0.0;
            for &(l, r) in input {
                emit(l, r);
            }
            return;
        }

        if !self.has_prev {
            self.prev = input[0];
            self.has_prev = true;
            self.pos = 0.0;
        }

        let step = src_rate as f64 / dst_rate as f64;
        let last_idx = (input.len() - 1) as f64;

        while self.pos < last_idx {
            let (l, r) = if self.pos < 0.0 {
                let frac = (self.pos + 1.0).clamp(0.0, 1.0) as f32;
                let (l0, r0) = self.prev;
                let (l1, r1) = input[0];
                (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
            } else {
                let idx = (self.pos as usize).min(input.len() - 2);
                let frac = (self.pos - idx as f64) as f32;
                let (l0, r0) = input[idx];
                let (l1, r1) = input[idx + 1];
                (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
            };
            emit(l, r);
            self.pos += step;
        }

        self.prev = *input.last().unwrap();
        self.pos -= input.len() as f64;
    }

    pub fn push_f32_to_i16(
        &mut self,
        input: &[(f32, f32)],
        src_rate: u32,
        dst_rate: u32,
        out: &mut Vec<i16>,
    ) {
        self.resample_stereo(input, src_rate, dst_rate, |l, r| {
            out.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            out.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        });
    }

    pub fn push_i16_stereo(
        &mut self,
        interleaved_stereo: &[i16],
        src_rate: u32,
        dst_rate: u32,
        out: &mut Vec<i16>,
    ) {
        if src_rate == dst_rate {
            out.extend_from_slice(interleaved_stereo);
            if interleaved_stereo.len() >= 2 {
                let n = interleaved_stereo.len();
                self.prev = (
                    f32::from(interleaved_stereo[n - 2]) / 32768.0,
                    f32::from(interleaved_stereo[n - 1]) / 32768.0,
                );
                self.has_prev = true;
                self.pos = 0.0;
            }
            return;
        }
        let mut pairs = Vec::with_capacity(interleaved_stereo.len() / 2);
        for chunk in interleaved_stereo.chunks_exact(2) {
            pairs.push((f32::from(chunk[0]) / 32768.0, f32::from(chunk[1]) / 32768.0));
        }
        self.push_f32_to_i16(&pairs, src_rate, dst_rate, out);
    }
}

pub struct AudioCapturer {
    stop_flag: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AudioCapturer {
    /// Starts capturing Windows loopback audio on a background thread and invokes `on_chunk`
    /// with interleaved 48kHz stereo `i16` samples (len = 960 i16 = 480 stereo frames).
    pub fn start<F>(mut on_chunk: F) -> Result<Self>
    where
        F: FnMut(&[i16]) + Send + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();

        let handle = thread::Builder::new()
            .name("lumadesk-wasapi".to_string())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                while !stop_clone.load(Ordering::Acquire) {
                    if let Err(e) = run_wasapi_loop(stop_clone.clone(), &mut on_chunk) {
                        warn!("WASAPI audio capture restarting: {e}");
                    }
                    if !stop_clone.load(Ordering::Acquire) {
                        thread::sleep(std::time::Duration::from_millis(250));
                    }
                }
                unsafe { CoUninitialize() };
            })?;

        Ok(Self {
            stop_flag,
            handle: Some(handle),
        })
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Raw stack-only VT_BLOB PROPVARIANT layout (never passed to PropVariantClear).
#[repr(C)]
struct RawBlobPropVariant {
    vt: u16,
    w_reserved1: u16,
    w_reserved2: u16,
    w_reserved3: u16,
    cb_size: u32,
    #[cfg(target_pointer_width = "64")]
    _pad: u32,
    p_blob_data: *mut u8,
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackHandler {
    done: Arc<(Mutex<Option<Result<IAudioClient, HRESULT>>>, Condvar)>,
}

impl IAgileObject_Impl for ProcessLoopbackHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let outcome = (|| -> Result<IAudioClient, HRESULT> {
            let op = activateoperation.ok_or(HRESULT(-2147467261i32))?; // E_POINTER
            let mut hr = HRESULT(0);
            let mut unknown = None;
            unsafe {
                op.GetActivateResult(&mut hr, &mut unknown)
                    .map_err(|e| e.code())?;
            }
            if hr.is_err() {
                return Err(hr);
            }
            let unk = unknown.ok_or(HRESULT(-2147467259i32))?; // E_FAIL
            unk.cast::<IAudioClient>().map_err(|e| e.code())
        })();
        let (lock, cv) = &*self.done;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(outcome);
            cv.notify_all();
        }
        Ok(())
    }
}

/// Attempts Win10 20348+ / Win11 Process Loopback excluding our own process tree (`GetCurrentProcessId`)
/// so iOS virtual microphone audio rendered by Strata NEVER loops back into the remote audio stream!
unsafe fn try_open_self_excluding_loopback() -> Result<(IAudioClient, u32, usize, u16, bool)> {
    assert_eq!(
        std::mem::size_of::<RawBlobPropVariant>(),
        std::mem::size_of::<PROPVARIANT>()
    );
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: GetCurrentProcessId(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let raw_pv = RawBlobPropVariant {
        vt: 65, // VT_BLOB
        w_reserved1: 0,
        w_reserved2: 0,
        w_reserved3: 0,
        cb_size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        #[cfg(target_pointer_width = "64")]
        _pad: 0,
        p_blob_data: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
    };

    let done = Arc::new((Mutex::new(None), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler =
        ProcessLoopbackHandler { done: done.clone() }.into();

    let _op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some((&raw_pv as *const RawBlobPropVariant).cast::<PROPVARIANT>()),
        &handler,
    )
    .context("ActivateAudioInterfaceAsync(Process_Loopback) failed")?;

    let (lock, cv) = &*done;
    let guard = lock.lock().unwrap();
    let (mut guard, _) = cv
        .wait_timeout_while(guard, Duration::from_secs(2), |opt| opt.is_none())
        .unwrap();
    let audio_client = match guard.take() {
        Some(Ok(c)) => c,
        Some(Err(hr)) => return Err(anyhow!("Process Loopback activation returned {hr:?}")),
        None => return Err(anyhow!("Process Loopback activation timed out")),
    };

    // Process loopback clients accept standard 48kHz stereo S16LE format directly (GetMixFormat is unsupported).
    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: TARGET_CHANNELS as u16,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * TARGET_CHANNELS as u32 * 2,
        nBlockAlign: TARGET_CHANNELS as u16 * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let hns_duration = 400_000i64;
    audio_client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            hns_duration,
            0,
            &fmt,
            None,
        )
        .context("Process Loopback IAudioClient::Initialize failed")?;
    info!("WASAPI Process Loopback active (self-excluded PID={} — zero mic echo loop!)", GetCurrentProcessId());
    Ok((audio_client, TARGET_SAMPLE_RATE, TARGET_CHANNELS as usize, 16, false))
}

fn run_wasapi_loop<F>(stop_flag: Arc<AtomicBool>, on_chunk: &mut F) -> Result<()>
where
    F: FnMut(&[i16]),
{
    unsafe {
        let (audio_client, src_rate, src_channels, bits, is_float) =
            match try_open_self_excluding_loopback() {
                Ok(v) => v,
                Err(err) => {
                    info!("Process Loopback unavailable ({err}), using default-endpoint WASAPI loopback");
                    let enumerator: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                            .context("Create MMDeviceEnumerator failed")?;
                    let device = enumerator
                        .GetDefaultAudioEndpoint(eRender, eConsole)
                        .context("GetDefaultAudioEndpoint failed")?;
                    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

                    let mix_ptr = audio_client.GetMixFormat()?;
                    let mix = *mix_ptr;
                    let src_rate = mix.nSamplesPerSec;
                    let src_channels = mix.nChannels as usize;
                    let bits = mix.wBitsPerSample;

                    let is_float = if mix.wFormatTag == WAVE_FORMAT_IEEE_FLOAT as u16 {
                        true
                    } else if mix.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG {
                        let ext = *(mix_ptr as *const WAVEFORMATEXTENSIBLE);
                        let sub = ext.SubFormat;
                        sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
                    } else {
                        false
                    };

                    info!(
                        "WASAPI loopback format: {}Hz {}ch {}bit float={}",
                        src_rate, src_channels, bits, is_float
                    );

                    // 40ms buffer duration in 100ns units
                    let hns_duration = 400_000i64;
                    let initialized = audio_client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        hns_duration,
                        0,
                        mix_ptr as *const WAVEFORMATEX,
                        None,
                    );
                    CoTaskMemFree(Some(mix_ptr as *const _));
                    initialized?;
                    (audio_client, src_rate, src_channels, bits, is_float)
                }
            };

        let capture_client: IAudioCaptureClient = audio_client.GetService()?;
        audio_client.Start()?;

        let _timer_guard = HighResTimerPeriod::new(1);
        let mut stereo_accum: Vec<i16> = Vec::with_capacity(CHUNK_FRAMES * 4);
        let mut resampler = StereoResampler::new();
        let mut temp_stereo: Vec<(f32, f32)> = Vec::new();

        while !stop_flag.load(Ordering::Relaxed) {
            let mut packet_len = match capture_client.GetNextPacketSize() {
                Ok(n) => n,
                Err(e) => {
                    warn!("WASAPI GetNextPacketSize failed ({e:?}), re-opening default audio endpoint");
                    let _ = audio_client.Stop();
                    thread::sleep(Duration::from_millis(120));
                    return Ok(());
                }
            };
            if packet_len == 0 {
                thread::sleep(Duration::from_millis(4));
                continue;
            }

            while packet_len > 0 && !stop_flag.load(Ordering::Relaxed) {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;

                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                temp_stereo.clear();
                temp_stereo.reserve(num_frames as usize);

                if silent || data_ptr.is_null() {
                    for _ in 0..num_frames {
                        temp_stereo.push((0.0, 0.0));
                    }
                } else if matches!(bits, 16 | 24 | 32) && src_channels > 0 {
                    let bytes_per_sample = usize::from(bits / 8);
                    let pcm = std::slice::from_raw_parts(data_ptr,
                        num_frames as usize * src_channels * bytes_per_sample);
                    for frame in pcm.chunks_exact(src_channels * bytes_per_sample) {
                        temp_stereo.push(downmix_frame_to_stereo(frame, src_channels, bits, is_float));
                    }
                }

                let _ = capture_client.ReleaseBuffer(num_frames);

                resampler.push_f32_to_i16(&temp_stereo, src_rate, TARGET_SAMPLE_RATE, &mut stereo_accum);

                let chunk_samples = CHUNK_FRAMES * TARGET_CHANNELS as usize;
                while stereo_accum.len() >= chunk_samples {
                    on_chunk(&stereo_accum[..chunk_samples]);
                    stereo_accum.drain(..chunk_samples);
                }

                packet_len = capture_client.GetNextPacketSize().unwrap_or(0);
            }
        }

        let _ = audio_client.Stop();
        Ok(())
    }
}

/// Converts one little-endian WASAPI PCM sample to normalized floating point.
pub fn pcm_sample(bytes: &[u8], float: bool) -> f32 {
    match bytes {
        &[a, b] => f32::from(i16::from_le_bytes([a, b])) / 32768.0,
        &[a, b, c] => i32::from_le_bytes([0, a, b, c]) as f32 / 2147483648.0,
        &[a, b, c, d] if float => f32::from_le_bytes([a, b, c, d]),
        &[a, b, c, d] => i32::from_le_bytes([a, b, c, d]) as f32 / 2147483648.0,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_5_1_preserves_center_and_surround_channels() {
        // 5.1 frame: FL=0, FR=0, FC=0.5, LFE=0.9 (ignored), SL=0.4, SR=0.2
        let mut frame = Vec::new();
        for v in [0.0f32, 0.0, 0.5, 0.9, 0.4, 0.2] {
            frame.extend_from_slice(&v.to_le_bytes());
        }
        let (l, r) = downmix_frame_to_stereo(&frame, 6, 32, true);
        let expected_l = 0.7071 * 0.5 + 0.7071 * 0.4;
        let expected_r = 0.7071 * 0.5 + 0.7071 * 0.2;
        assert!((l - expected_l).abs() < 1e-4, "l={l} expected={expected_l}");
        assert!((r - expected_r).abs() < 1e-4, "r={r} expected={expected_r}");
    }

    #[test]
    fn stateful_resampler_preserves_continuity_across_packet_boundaries() {
        let mut one_shot_resampler = StereoResampler::new();
        let mut chunked_resampler = StereoResampler::new();
        let full: Vec<(f32, f32)> = (0..882)
            .map(|i| {
                let s = ((i as f32) * 0.05).sin() * 0.6;
                (s, -s * 0.5)
            })
            .collect();

        let mut expected = Vec::new();
        one_shot_resampler.push_f32_to_i16(&full, 44_100, 48_000, &mut expected);

        let mut chunked = Vec::new();
        for slice in full.chunks(73) {
            chunked_resampler.push_f32_to_i16(slice, 44_100, 48_000, &mut chunked);
        }

        // Only the very last fractional boundary sample might wait for the next packet.
        assert!((expected.len() as isize - chunked.len() as isize).abs() <= 2);
        let common = expected.len().min(chunked.len());
        assert!(common > 1800);
        for i in 0..common {
            assert!(
                (expected[i] - chunked[i]).abs() <= 1,
                "mismatch at sample {i}: expected={} chunked={}",
                expected[i],
                chunked[i]
            );
        }
    }
}
