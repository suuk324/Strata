//! Real iOS -> Windows Virtual Microphone WASAPI Render Pipeline (Strata v3.0).
//!
//! Discovers Microsoft WHQL-signed free virtual audio cable pairs (VB-Audio Virtual Cable
//! `CABLE Input` -> `CABLE Output`, VoiceMeeter, Virtual Audio Cable, etc.) and streams
//! decoded iOS voice packets (`PcmS16Le` or 4:1 `ImaAdpcm`) into the virtual cable's
//! WASAPI render endpoint with a bounded low-latency jitter buffer and click-free fade-out.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lumadesk_proto::audio_codec::decode_stereo_packet;
use lumadesk_proto::media::{AudioCodecId, AudioPacket};
use opus_pure::{OpusDecoder, MAX_PACKET_SAMPLES};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use crate::mute::{
    enumerate_active_capture_endpoints, enumerate_active_render_endpoints,
    get_default_render_endpoint_id, AudioEndpointInfo,
};
use crate::{HighResTimerPeriod, StereoResampler};

pub const MIC_TARGET_SAMPLE_RATE: u32 = 48_000;
pub const MIC_TARGET_CHANNELS: u16 = 2;
/// Maximum buffered stereo samples (~85ms @ 48kHz stereo = 8,160 i16) to keep voice latency tight.
const MAX_JITTER_SAMPLES: usize = 48_000 * 2 * 85 / 1000;
/// Pre-roll target (~25ms) before unmuting render after silence so minor UDP jitter doesn't crackle.
const PREROLL_SAMPLES: usize = 48_000 * 2 * 25 / 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicEndpointChoice {
    pub id: String,
    pub name: String,
    pub is_virtual_cable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualMicStatus {
    pub ready: bool,
    pub render_device_id: Option<String>,
    pub render_device_name: Option<String>,
    pub capture_device_id: Option<String>,
    pub capture_device_name: Option<String>,
    pub using_virtual_cable: bool,
    #[serde(default)]
    pub direct_speaker_active: bool,
    pub available_outputs: Vec<MicEndpointChoice>,
}

fn is_virtual_mic_render_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("cable input")
        || lower.contains("vb-audio virtual cable")
        || lower.contains("voicemeeter input")
        || lower.contains("voicemeeter aux input")
        || lower.contains("voicemeeter vaio")
        || lower.contains("virtual audio cable")
        || (lower.contains("line 1") && lower.contains("virtual"))
        || lower.contains("strata virtual mic")
}

fn is_matching_virtual_mic_capture_name(render_name: &str, capture_name: &str) -> bool {
    let r = render_name.to_lowercase();
    let c = capture_name.to_lowercase();
    if r.contains("cable input") || r.contains("vb-audio virtual cable") {
        return c.contains("cable output") || c.contains("vb-audio virtual cable");
    }
    if r.contains("voicemeeter aux") {
        return c.contains("voicemeeter aux output") || c.contains("voicemeeter out b2");
    }
    if r.contains("voicemeeter") {
        return c.contains("voicemeeter output") || c.contains("voicemeeter out b1");
    }
    if r.contains("line 1") {
        return c.contains("line 1");
    }
    false
}

fn match_capture_for_render<'a>(
    render: &AudioEndpointInfo,
    captures: &'a [AudioEndpointInfo],
) -> Option<&'a AudioEndpointInfo> {
    captures
        .iter()
        .find(|c| is_matching_virtual_mic_capture_name(&render.friendly_name, &c.friendly_name))
}

fn select_virtual_mic_render_target<'a>(
    renders: &'a [AudioEndpointInfo],
    preferred_render_id: Option<&str>,
    default_render_id: Option<&str>,
    direct_speaker_fallback: bool,
) -> Option<(&'a AudioEndpointInfo, bool)> {
    let preferred = preferred_render_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|wanted| renders.iter().find(|r| r.id == wanted));
    if let Some(ep) = preferred {
        return Some((ep, is_virtual_mic_render_name(&ep.friendly_name)));
    }
    if let Some(vc) = renders
        .iter()
        .find(|r| is_virtual_mic_render_name(&r.friendly_name))
    {
        return Some((vc, true));
    }
    if direct_speaker_fallback {
        let speaker = default_render_id
            .and_then(|id| {
                renders
                    .iter()
                    .find(|r| r.id == id && !is_virtual_mic_render_name(&r.friendly_name))
            })
            .or_else(|| {
                renders
                    .iter()
                    .find(|r| !is_virtual_mic_render_name(&r.friendly_name) && !r.is_virtual_sink)
            })
            .or_else(|| {
                renders
                    .iter()
                    .find(|r| !is_virtual_mic_render_name(&r.friendly_name))
            });
        if let Some(ep) = speaker {
            return Some((ep, false));
        }
    }
    None
}

/// Probes Windows audio endpoints for a virtual microphone cable, explicit target, or
/// (when `direct_speaker_fallback` is true) Windows' default physical speaker.
pub fn probe_virtual_mic_status_with_fallback(
    preferred_render_id: Option<&str>,
    direct_speaker_fallback: bool,
) -> VirtualMicStatus {
    let renders = enumerate_active_render_endpoints().unwrap_or_default();
    let captures = enumerate_active_capture_endpoints().unwrap_or_default();
    let default_render_id = if direct_speaker_fallback {
        get_default_render_endpoint_id().ok()
    } else {
        None
    };

    let available_outputs: Vec<MicEndpointChoice> = renders
        .iter()
        .map(|ep| MicEndpointChoice {
            id: ep.id.clone(),
            name: ep.friendly_name.clone(),
            is_virtual_cable: is_virtual_mic_render_name(&ep.friendly_name),
        })
        .collect();

    if let Some((render_ep, is_vc)) = select_virtual_mic_render_target(
        &renders,
        preferred_render_id,
        default_render_id.as_deref(),
        direct_speaker_fallback,
    ) {
        let capture_ep = if is_vc {
            match_capture_for_render(render_ep, &captures)
        } else {
            None
        };
        VirtualMicStatus {
            ready: true,
            render_device_id: Some(render_ep.id.clone()),
            render_device_name: Some(render_ep.friendly_name.clone()),
            capture_device_id: capture_ep.map(|c| c.id.clone()),
            capture_device_name: capture_ep.map(|c| c.friendly_name.clone()),
            using_virtual_cable: is_vc,
            direct_speaker_active: !is_vc,
            available_outputs,
        }
    } else {
        VirtualMicStatus {
            ready: false,
            render_device_id: None,
            render_device_name: None,
            capture_device_id: None,
            capture_device_name: None,
            using_virtual_cable: false,
            direct_speaker_active: false,
            available_outputs,
        }
    }
}

/// Probes Windows audio endpoints for a ready virtual microphone cable (or user-selected target).
pub fn probe_virtual_mic_status(preferred_render_id: Option<&str>) -> VirtualMicStatus {
    probe_virtual_mic_status_with_fallback(preferred_render_id, false)
}

struct MicDecoderState {
    opus: OpusDecoder,
    decode_scratch: Vec<f32>,
    resampler: StereoResampler,
}

impl MicDecoderState {
    fn new() -> Result<Self> {
        let opus = OpusDecoder::new(MIC_TARGET_SAMPLE_RATE as i32, MIC_TARGET_CHANNELS as usize)
            .map_err(|e| anyhow::anyhow!("Mic OpusDecoder::new failed: {e:?}"))?;
        Ok(Self {
            opus,
            decode_scratch: vec![0.0f32; MAX_PACKET_SAMPLES * MIC_TARGET_CHANNELS as usize],
            resampler: StereoResampler::new(),
        })
    }

    fn decode_packet(&mut self, pkt: &AudioPacket) -> Vec<i16> {
        if pkt.codec == AudioCodecId::Opus {
            if pkt.data.is_empty() {
                return Vec::new();
            }
            let Ok(frames) = self.opus.decode(
                &pkt.data,
                MAX_PACKET_SAMPLES,
                &mut self.decode_scratch,
            ) else {
                return Vec::new();
            };
            // Supports both 10ms (480 frames) and 20ms (960 frames) Opus packets dynamically.
            let count = frames * MIC_TARGET_CHANNELS as usize;
            let mut out = Vec::with_capacity(count);
            for &s in &self.decode_scratch[..count] {
                out.push((s.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            }
            return out;
        }

        if pkt.codec == AudioCodecId::PcmS16Le
            && (pkt.channels == 0 || pkt.data.len() % (2 * usize::from(pkt.channels)) != 0)
        {
            return Vec::new();
        }
        let raw_samples: Vec<i16> = match pkt.codec {
            AudioCodecId::PcmS16Le => {
                let mut out = Vec::with_capacity(pkt.data.len() / 2);
                for chunk in pkt.data.chunks_exact(2) {
                    out.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                }
                out
            }
            AudioCodecId::ImaAdpcm => decode_stereo_packet(&pkt.data),
            AudioCodecId::Opus => unreachable!(),
        };

        if raw_samples.is_empty() {
            return Vec::new();
        }

        let stereo: Vec<i16> = if pkt.channels == 1 && pkt.codec == AudioCodecId::PcmS16Le {
            let mut s = Vec::with_capacity(raw_samples.len() * 2);
            for sample in raw_samples {
                s.push(sample);
                s.push(sample);
            }
            s
        } else {
            raw_samples
        };

        let src_rate = pkt.sample_rate.max(8_000);
        if src_rate == MIC_TARGET_SAMPLE_RATE {
            return stereo;
        }

        let mut out = Vec::with_capacity(
            ((stereo.len() / 2) as u64 * u64::from(MIC_TARGET_SAMPLE_RATE) / u64::from(src_rate))
                as usize
                * 2
                + 4,
        );
        self.resampler
            .push_i16_stereo(&stereo, src_rate, MIC_TARGET_SAMPLE_RATE, &mut out);
        out
    }
}

/// Decodes a standalone `AudioPacket` into interleaved 48kHz stereo `i16` samples.
pub fn decode_mic_packet_to_stereo_48k(pkt: &AudioPacket) -> Vec<i16> {
    match MicDecoderState::new() {
        Ok(mut st) => st.decode_packet(pkt),
        Err(_) => Vec::new(),
    }
}

pub struct MicRenderer {
    render_device_id: String,
    render_device_name: String,
    capture_device_id: Option<String>,
    ring: Arc<Mutex<VecDeque<i16>>>,
    decoder_state: Mutex<MicDecoderState>,
    stop_flag: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    rms_bits: Arc<AtomicU32>,
    last_push: Mutex<Instant>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MicRenderer {
    pub fn start(
        render_device_id: String,
        render_device_name: String,
        capture_device_id: Option<String>,
        auto_default_comm_mic: bool,
    ) -> Result<Self> {
        let decoder_state = Mutex::new(MicDecoderState::new()?);
        let ring = Arc::new(Mutex::new(VecDeque::<i16>::with_capacity(MAX_JITTER_SAMPLES)));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let rms_bits = Arc::new(AtomicU32::new(0));

        let dev_id_clone = render_device_id.clone();
        let dev_name_clone = render_device_name.clone();
        let ring_clone = ring.clone();
        let stop_clone = stop_flag.clone();
        let ready_clone = ready.clone();
        let comm_mic = if auto_default_comm_mic { capture_device_id.clone() } else { None };
        let handle = thread::Builder::new()
            .name("lumadesk-mic-render".to_string())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                while !stop_clone.load(Ordering::Acquire) {
                    if let Err(e) = run_mic_wasapi_render(
                        &dev_id_clone, &dev_name_clone, ring_clone.clone(), stop_clone.clone(),
                        &ready_clone, comm_mic.as_deref(),
                    ) {
                        warn!("Virtual mic WASAPI render restarting: {e:#}");
                    }
                    ready_clone.store(false, Ordering::Release);
                    if !stop_clone.load(Ordering::Acquire) {
                        ring_clone.lock().unwrap().clear();
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                unsafe { CoUninitialize() };
            })?;

        Ok(Self {
            render_device_id,
            render_device_name,
            capture_device_id,
            ring,
            decoder_state,
            stop_flag,
            ready,
            rms_bits,
            last_push: Mutex::new(Instant::now()),
            handle: Some(handle),
        })
    }

    pub fn render_device_id(&self) -> &str {
        &self.render_device_id
    }

    pub fn render_device_name(&self) -> &str {
        &self.render_device_name
    }

    pub fn capture_device_id(&self) -> Option<&str> {
        self.capture_device_id.as_deref()
    }

    pub fn idle_duration(&self) -> Duration {
        self.last_push.lock().unwrap().elapsed()
    }

    pub fn rms_level(&self) -> f32 {
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed))
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.has_exited()
    }

    pub fn has_exited(&self) -> bool {
        self.handle.as_ref().is_none_or(|handle| handle.is_finished())
    }

    pub fn push_packet(&self, pkt: &AudioPacket) -> bool {
        let samples = self.decoder_state.lock().unwrap().decode_packet(pkt);
        if samples.is_empty() {
            return false;
        }
        // Compute normalized RMS voice level [0.0, 1.0]
        let sum_sq: f64 = samples
            .iter()
            .map(|&s| {
                let n = s as f64 / 32768.0;
                n * n
            })
            .sum();
        let rms = (sum_sq / samples.len() as f64).sqrt().clamp(0.0, 1.0) as f32;
        self.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
        *self.last_push.lock().unwrap() = Instant::now();

        let mut g = self.ring.lock().unwrap();
        if g.len() + samples.len() > MAX_JITTER_SAMPLES {
            let excess = (g.len() + samples.len()).saturating_sub(MAX_JITTER_SAMPLES);
            // Keep stereo L/R alignment on drop and apply smooth 3ms fade-in at splice point
            let drop_n = (excess + (excess & 1)).min(g.len());
            g.drain(..drop_n);
            let fade_frames = (g.len() / 2).min(144);
            for f in 0..fade_frames {
                let gain = (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
                g[f * 2] = (g[f * 2] as f32 * gain) as i16;
                g[f * 2 + 1] = (g[f * 2 + 1] as f32 * gain) as i16;
            }
        }
        g.extend(samples);
        true
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
            crate::mute::restore_original_mic_endpoint();
        }
    }
}

impl Drop for MicRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_mic_wasapi_render(
    device_id: &str,
    device_name: &str,
    ring: Arc<Mutex<VecDeque<i16>>>,
    stop_flag: Arc<AtomicBool>,
    ready: &AtomicBool,
    comm_mic: Option<&str>,
) -> Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("Create MMDeviceEnumerator failed")?;
        let wide_id: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        let device = enumerator
            .GetDevice(PCWSTR(wide_id.as_ptr()))
            .with_context(|| format!("GetDevice failed for mic render '{device_name}'"))?;
        let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: MIC_TARGET_CHANNELS,
            nSamplesPerSec: MIC_TARGET_SAMPLE_RATE,
            nAvgBytesPerSec: MIC_TARGET_SAMPLE_RATE * MIC_TARGET_CHANNELS as u32 * 2,
            nBlockAlign: MIC_TARGET_CHANNELS * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        // 40ms shared-mode render buffer with automatic Windows PCM/SRC format conversion
        let hns_duration = 400_000i64;
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                hns_duration,
                0,
                &fmt,
                None,
            )
            .with_context(|| format!("WASAPI mic render Initialize failed on '{device_name}'"))?;

        let buffer_frames = audio_client.GetBufferSize()?;
        let render_client: IAudioRenderClient = audio_client.GetService()?;
        audio_client.Start()?;
        if !stop_flag.load(Ordering::Relaxed) {
            if let Some(device_id) = comm_mic {
                if let Err(error) = crate::mute::enable_virtual_mic_default(device_id) {
                    warn!("Auto-switching default communications mic failed: {error}");
                }
            }
            ready.store(true, Ordering::Release);
        }
        info!(
            "Virtual mic WASAPI render started on '{}' (48kHz stereo S16LE, buffer={} frames)",
            device_name, buffer_frames
        );

        let _timer_guard = HighResTimerPeriod::new(1);
        let mut primed = false;
        let mut was_underrun = false;
        let mut consec_empty_ticks = 0u32;
        let mut last_sample = (0i16, 0i16);

        while !stop_flag.load(Ordering::Relaxed) {
            let padding = match audio_client.GetCurrentPadding() {
                Ok(p) => p,
                Err(e) => {
                    warn!("Virtual mic GetCurrentPadding failed: {e:?}");
                    break;
                }
            };
            let avail_frames = buffer_frames.saturating_sub(padding) as usize;
            if avail_frames < 120 {
                thread::sleep(Duration::from_millis(3));
                continue;
            }

            let frames_to_write = avail_frames.min(480);
            let samples_needed = frames_to_write * 2;
            let mut chunk: Vec<i16> = Vec::with_capacity(samples_needed);
            {
                let mut g = ring.lock().unwrap();
                if !primed && g.len() >= PREROLL_SAMPLES {
                    primed = true;
                    was_underrun = true;
                    consec_empty_ticks = 0;
                }
                if primed {
                    let take = samples_needed.min(g.len()) & !1;
                    chunk.extend(g.drain(..take));
                    if chunk.is_empty() {
                        was_underrun = true;
                        consec_empty_ticks = consec_empty_ticks.saturating_add(1);
                        // Only re-enter pre-roll after sustained inactivity (~120ms),
                        // avoiding a full 25ms cutout on transient UDP jitter.
                        if consec_empty_ticks >= 40 {
                            primed = false;
                        }
                    } else {
                        consec_empty_ticks = 0;
                    }
                }
            }

            if was_underrun && !chunk.is_empty() {
                let fade_frames = (chunk.len() / 2).min(144);
                for f in 0..fade_frames {
                    let gain = (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
                    chunk[f * 2] = (chunk[f * 2] as f32 * gain) as i16;
                    chunk[f * 2 + 1] = (chunk[f * 2 + 1] as f32 * gain) as i16;
                }
                if chunk.len() >= samples_needed {
                    was_underrun = false;
                }
            }

            let buf_ptr = match render_client.GetBuffer(frames_to_write as u32) {
                Ok(p) => p,
                Err(e) => {
                    warn!("Virtual mic GetBuffer failed: {e:?}");
                    break;
                }
            };
            if buf_ptr.is_null() {
                let _ = render_client.ReleaseBuffer(0, 0);
                thread::sleep(Duration::from_millis(4));
                continue;
            }

            let dst = std::slice::from_raw_parts_mut(buf_ptr as *mut i16, samples_needed);
            let copy_len = chunk.len().min(samples_needed);
            if copy_len > 0 {
                dst[..copy_len].copy_from_slice(&chunk[..copy_len]);
                last_sample = (dst[copy_len - 2], dst[copy_len - 1]);
            }
            // Click-free smooth fade-to-zero (up to 3ms = 144 frames) on underrun tail
            if copy_len < samples_needed {
                was_underrun = true;
                let rem_frames = (samples_needed - copy_len) / 2;
                let fade_frames = rem_frames.min(144);
                for f in 0..rem_frames {
                    let idx = copy_len + f * 2;
                    if f < fade_frames && (last_sample.0 != 0 || last_sample.1 != 0) {
                        let gain = 1.0 - (f as f32 + 1.0) / (fade_frames as f32 + 1.0);
                        dst[idx] = (last_sample.0 as f32 * gain) as i16;
                        dst[idx + 1] = (last_sample.1 as f32 * gain) as i16;
                    } else {
                        dst[idx] = 0;
                        dst[idx + 1] = 0;
                    }
                }
                last_sample = (0, 0);
            }

            if render_client.ReleaseBuffer(frames_to_write as u32, 0).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(3));
        }

        let _ = audio_client.Stop();
        info!("Virtual mic WASAPI render stopped on '{}'", device_name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumadesk_proto::audio_codec::encode_stereo_packet;

    #[test]
    fn detects_virtual_cable_names_and_pairs_capture_endpoints() {
        assert!(is_virtual_mic_render_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_mic_render_name("VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"));
        assert!(!is_virtual_mic_render_name("Speakers (Realtek(R) Audio)"));

        assert!(is_matching_virtual_mic_capture_name(
            "CABLE Input (VB-Audio Virtual Cable)",
            "CABLE Output (VB-Audio Virtual Cable)"
        ));
        assert!(is_matching_virtual_mic_capture_name(
            "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)",
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)"
        ));
        assert!(!is_matching_virtual_mic_capture_name(
            "CABLE Input (VB-Audio Virtual Cable)",
            "Microphone (USB Audio Device)"
        ));
    }

    #[test]
    fn decodes_adpcm_and_mono_pcm_mic_packets() {
        let mut stereo_sine = Vec::new();
        for i in 0..480 {
            let s = ((i as f32 * 0.1).sin() * 14000.0) as i16;
            stereo_sine.push(s);
            stereo_sine.push(s);
        }
        let adpcm_bytes = encode_stereo_packet(&stereo_sine);
        let pkt = AudioPacket {
            frame_id: 1,
            timestamp_us: 1000,
            codec: AudioCodecId::ImaAdpcm,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 480,
            data: adpcm_bytes,
        };
        let decoded = decode_mic_packet_to_stereo_48k(&pkt);
        assert_eq!(decoded.len(), 960);

        let mono_bytes: Vec<u8> = [1000i16, -1000i16]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let mono_pkt = AudioPacket {
            frame_id: 2,
            timestamp_us: 2000,
            codec: AudioCodecId::PcmS16Le,
            channels: 1,
            sample_rate: 48_000,
            sample_count: 2,
            data: mono_bytes,
        };
        assert_eq!(
            decode_mic_packet_to_stereo_48k(&mono_pkt),
            vec![1000, 1000, -1000, -1000]
        );
    }

    #[test]
    fn probe_virtual_mic_status_succeeds_without_panicking() {
        let status = probe_virtual_mic_status(None);
        assert!(status.available_outputs.len() < 128);
    }

    #[test]
    fn decodes_opus_10ms_and_20ms_packets_and_resamples_continuously() {
        use opus_pure::{Application, OpusEncoder, MAX_PACKET_BYTES};

        let mut enc = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
        enc.bitrate_bps = 64_000;
        let mut decoder = MicDecoderState::new().unwrap();

        // 10ms = 480 frames stereo
        let pcm_10ms: Vec<f32> = (0..480)
            .flat_map(|i| {
                let s = (i as f32 * 0.08).sin() * 0.5;
                [s, -s]
            })
            .collect();
        let mut opus_10 = [0u8; MAX_PACKET_BYTES];
        let n10 = enc.encode(&pcm_10ms, 480, &mut opus_10).unwrap();
        let pkt_10 = AudioPacket {
            frame_id: 1,
            timestamp_us: 10_000,
            codec: AudioCodecId::Opus,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 480,
            data: opus_10[..n10].to_vec(),
        };
        let dec10 = decoder.decode_packet(&pkt_10);
        assert_eq!(dec10.len(), 960, "10ms Opus must decode to 480 stereo frames (960 i16)");

        // 20ms = 960 frames stereo on the same stateful decoder
        let pcm_20ms: Vec<f32> = (480..1440)
            .flat_map(|i| {
                let s = (i as f32 * 0.08).sin() * 0.5;
                [s, -s]
            })
            .collect();
        let mut opus_20 = [0u8; MAX_PACKET_BYTES];
        let n20 = enc.encode(&pcm_20ms, 960, &mut opus_20).unwrap();
        let pkt_20 = AudioPacket {
            frame_id: 2,
            timestamp_us: 30_000,
            codec: AudioCodecId::Opus,
            channels: 2,
            sample_rate: 48_000,
            sample_count: 960,
            data: opus_20[..n20].to_vec(),
        };
        let dec20 = decoder.decode_packet(&pkt_20);
        assert_eq!(dec20.len(), 1920, "20ms Opus must decode to 960 stereo frames (1920 i16)");

        // Non-48kHz stateful resampler continuity
        let mut state_one = MicDecoderState::new().unwrap();
        let mut state_chunked = MicDecoderState::new().unwrap();
        let full_44k: Vec<i16> = (0..882)
            .flat_map(|i| {
                let s = ((i as f32 * 0.06).sin() * 12000.0) as i16;
                [s, s]
            })
            .collect();
        let full_bytes: Vec<u8> = full_44k.iter().flat_map(|s| s.to_le_bytes()).collect();
        let one_pkt = AudioPacket {
            frame_id: 3,
            timestamp_us: 40_000,
            codec: AudioCodecId::PcmS16Le,
            channels: 2,
            sample_rate: 44_100,
            sample_count: 882,
            data: full_bytes,
        };
        let out_one = state_one.decode_packet(&one_pkt);

        let mut out_chunked = Vec::new();
        for (idx, chunk) in full_44k.chunks(294).enumerate() {
            let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
            let pkt = AudioPacket {
                frame_id: idx as u32 + 10,
                timestamp_us: idx as u64 * 1000,
                codec: AudioCodecId::PcmS16Le,
                channels: 2,
                sample_rate: 44_100,
                sample_count: (chunk.len() / 2) as u16,
                data: bytes,
            };
            out_chunked.extend(state_chunked.decode_packet(&pkt));
        }
        assert!((out_one.len() as isize - out_chunked.len() as isize).abs() <= 2);
        let common = out_one.len().min(out_chunked.len());
        assert!(common > 1800);
        for i in 0..common {
            assert!((out_one[i] - out_chunked[i]).abs() <= 1);
        }
    }

    #[test]
    fn direct_speaker_fallback_routes_to_default_speaker_only_when_enabled() {
        let renders = vec![
            AudioEndpointInfo {
                id: "spk-1".into(),
                friendly_name: "Speakers (Realtek Audio)".into(),
                is_virtual_sink: false,
            },
            AudioEndpointInfo {
                id: "spk-default".into(),
                friendly_name: "Headphones (USB DAC)".into(),
                is_virtual_sink: false,
            },
        ];
        assert!(
            select_virtual_mic_render_target(&renders, None, Some("spk-default"), false).is_none()
        );
        let picked = select_virtual_mic_render_target(&renders, None, Some("spk-default"), true)
            .expect("should fall back to default physical speaker");
        assert_eq!(picked.0.id, "spk-default");
        assert!(!picked.1);

        let with_cable = vec![
            renders[1].clone(),
            AudioEndpointInfo {
                id: "vc-1".into(),
                friendly_name: "CABLE Input (VB-Audio Virtual Cable)".into(),
                is_virtual_sink: true,
            },
        ];
        let picked_vc = select_virtual_mic_render_target(&with_cable, None, Some("spk-default"), true)
            .expect("should prefer virtual cable when present");
        assert_eq!(picked_vc.0.id, "vc-1");
        assert!(picked_vc.1);
    }
}
