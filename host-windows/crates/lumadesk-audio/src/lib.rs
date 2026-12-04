//! Zero-driver Windows WASAPI system audio loopback capture + user-mode IPolicyConfig host mute.
//! Outputs clean 48kHz stereo S16LE PCM chunks (10ms = 480 frames per chunk).

pub mod mute;
pub mod opus_enc;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u8 = 2;
pub const CHUNK_FRAMES: usize = 480; // 10ms @ 48kHz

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
                if let Err(e) = run_wasapi_loop(stop_clone, &mut on_chunk) {
                    warn!("WASAPI audio capture stopped: {e}");
                }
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

fn run_wasapi_loop<F>(stop_flag: Arc<AtomicBool>, on_chunk: &mut F) -> Result<()>
where
    F: FnMut(&[i16]),
{
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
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
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            hns_duration,
            0,
            mix_ptr as *const WAVEFORMATEX,
            None,
        )?;
        CoTaskMemFree(Some(mix_ptr as *const _));

        let capture_client: IAudioCaptureClient = audio_client.GetService()?;
        audio_client.Start()?;

        let mut stereo_accum: Vec<i16> = Vec::with_capacity(CHUNK_FRAMES * 4);
        let mut resample_pos: f64 = 0.0;
        let rate_ratio = src_rate as f64 / TARGET_SAMPLE_RATE as f64;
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
                } else if is_float && bits == 32 {
                    let floats = std::slice::from_raw_parts(
                        data_ptr as *const f32,
                        num_frames as usize * src_channels,
                    );
                    for f in 0..num_frames as usize {
                        let base = f * src_channels;
                        let l = floats[base];
                        let r = if src_channels > 1 { floats[base + 1] } else { l };
                        temp_stereo.push((l, r));
                    }
                } else if bits == 16 {
                    let ints = std::slice::from_raw_parts(
                        data_ptr as *const i16,
                        num_frames as usize * src_channels,
                    );
                    for f in 0..num_frames as usize {
                        let base = f * src_channels;
                        let l = ints[base] as f32 / 32768.0;
                        let r = if src_channels > 1 {
                            ints[base + 1] as f32 / 32768.0
                        } else {
                            l
                        };
                        temp_stereo.push((l, r));
                    }
                }

                let _ = capture_client.ReleaseBuffer(num_frames);

                if src_rate == TARGET_SAMPLE_RATE {
                    for &(l, r) in &temp_stereo {
                        stereo_accum.push((l.clamp(-1.0, 1.0) * 32767.0) as i16);
                        stereo_accum.push((r.clamp(-1.0, 1.0) * 32767.0) as i16);
                    }
                } else if !temp_stereo.is_empty() {
                    let n = temp_stereo.len() as f64;
                    while resample_pos < n {
                        let idx = (resample_pos as usize).min(temp_stereo.len() - 1);
                        let next_idx = (idx + 1).min(temp_stereo.len() - 1);
                        let frac = (resample_pos - idx as f64) as f32;
                        let (l0, r0) = temp_stereo[idx];
                        let (l1, r1) = temp_stereo[next_idx];
                        let l = l0 + (l1 - l0) * frac;
                        let r = r0 + (r1 - r0) * frac;
                        stereo_accum.push((l.clamp(-1.0, 1.0) * 32767.0) as i16);
                        stereo_accum.push((r.clamp(-1.0, 1.0) * 32767.0) as i16);
                        resample_pos += rate_ratio;
                    }
                    resample_pos -= n;
                }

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
