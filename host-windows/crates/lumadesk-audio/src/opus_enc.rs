//! Pure-Rust RFC 6716 Opus Low-Latency Stereo Encoder (48kHz, 10ms = 480 frames/ch).
//! Eliminates >1500B / >1280B IPv6 MTU fragmentation drops caused by raw 10ms PCM (1972B).
//! Outputs ~120–180 byte packets directly compatible with Apple's native `kAudioFormatOpus` decoder.

use anyhow::{anyhow, Result};
use opus_pure::{Application, OpusEncoder, MAX_PACKET_BYTES};

use crate::{CHUNK_FRAMES, TARGET_CHANNELS, TARGET_SAMPLE_RATE};

pub struct LowLatencyOpusEncoder {
    inner: OpusEncoder,
    scratch: Vec<u8>,
}

impl LowLatencyOpusEncoder {
    /// Creates a 48kHz stereo `RestrictedLowDelay` (pure CELT, zero lookahead) Opus encoder.
    pub fn new(bitrate_bps: u32) -> Result<Self> {
        let mut inner = OpusEncoder::new(
            TARGET_SAMPLE_RATE as i32,
            TARGET_CHANNELS as usize,
            Application::RestrictedLowDelay,
        )
        .map_err(|e| anyhow!("init opus-pure encoder failed: {e:?}"))?;
        inner.bitrate_bps = bitrate_bps.clamp(32_000, 256_000) as i32;
        Ok(Self {
            inner,
            scratch: vec![0u8; MAX_PACKET_BYTES],
        })
    }

    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) {
        self.inner.bitrate_bps = bitrate_bps.clamp(32_000, 256_000) as i32;
    }

    /// Encodes one 10ms stereo chunk (960 interleaved `i16` samples = 480 frames/ch).
    pub fn encode_10ms_stereo(&mut self, interleaved_pcm: &[i16]) -> Result<Vec<u8>> {
        if interleaved_pcm.len() != CHUNK_FRAMES * TARGET_CHANNELS as usize {
            return Err(anyhow!(
                "expected {} interleaved i16 samples (10ms stereo), got {}",
                CHUNK_FRAMES * TARGET_CHANNELS as usize,
                interleaved_pcm.len()
            ));
        }
        let n = self
            .inner
            .encode_s16(interleaved_pcm, CHUNK_FRAMES, &mut self.scratch)
            .map_err(|e| anyhow!("opus encode_s16 failed: {e:?}"))?;
        Ok(self.scratch[..n].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::OpusDecoder;
    use std::time::Instant;

    #[test]
    fn opus_10ms_stereo_roundtrip_and_mtu_gate() {
        let mut enc = LowLatencyOpusEncoder::new(128_000).unwrap();
        let mut dec = OpusDecoder::new(48_000, 2).unwrap();

        let mut pcm = vec![0i16; CHUNK_FRAMES * 2];
        let mut out_pcm = vec![0i16; CHUNK_FRAMES * 2];

        let t0 = Instant::now();
        let mut max_pkt_len = 0usize;
        let mut decoded_energy = 0.0f64;

        for frame_idx in 0..20usize {
            for i in 0..CHUNK_FRAMES {
                let t = (frame_idx * CHUNK_FRAMES + i) as f64 / 48_000.0;
                let l = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 14000.0;
                let r = (2.0 * std::f64::consts::PI * 880.0 * t).sin() * 14000.0;
                pcm[i * 2] = l as i16;
                pcm[i * 2 + 1] = r as i16;
            }
            let pkt = enc.encode_10ms_stereo(&pcm).unwrap();
            assert!(!pkt.is_empty());
            // Gate 3: Audio payload + UDP V5 overhead (52B) must stay strictly <= 1200B MTU
            assert!(
                pkt.len() + 52 <= 1200,
                "Opus packet exceeded 1200B MTU gate: {} bytes",
                pkt.len() + 52
            );
            max_pkt_len = max_pkt_len.max(pkt.len());

            let samples = dec.decode_s16(&pkt, CHUNK_FRAMES, &mut out_pcm).unwrap();
            assert_eq!(samples, CHUNK_FRAMES);
            if frame_idx >= 5 {
                for &s in &out_pcm {
                    decoded_energy += (s as f64) * (s as f64);
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let ms_per_frame = elapsed_ms / 20.0;
        println!(
            "Opus 10ms stereo 128kbps: max_pkt={} bytes (<=1200B MTU), avg={:.2} ms/frame",
            max_pkt_len, ms_per_frame
        );
        assert!(decoded_energy > 1e10, "decoded Opus audio energy too low");
    }
}
