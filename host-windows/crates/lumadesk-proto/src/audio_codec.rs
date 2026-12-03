//! Stereo IMA-ADPCM codec (4:1 compression, 0-frame delay, zero external deps).
//! Used for low-bandwidth WAN audio; LAN defaults to lossless PCM_S16LE.

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Default, Clone, Copy)]
struct ChannelState {
    predictor: i32,
    step_index: i32,
}

impl ChannelState {
    #[inline]
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut diff = sample as i32 - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            delta += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    #[inline]
    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut delta = step >> 3;
        if (nibble & 4) != 0 {
            delta += step;
        }
        if (nibble & 2) != 0 {
            delta += step >> 1;
        }
        if (nibble & 1) != 0 {
            delta += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// Encodes one self-contained stereo IMA-ADPCM packet (header carries initial states so UDP loss doesn't drift).
/// Input: interleaved stereo i16 `[L0, R0, L1, R1, ...]`.
pub fn encode_stereo_packet(samples: &[i16]) -> Vec<u8> {
    let frames = samples.len() / 2;
    if frames == 0 {
        return Vec::new();
    }
    let mut left = ChannelState {
        predictor: samples[0] as i32,
        step_index: 0,
    };
    let mut right = ChannelState {
        predictor: samples[1] as i32,
        step_index: 0,
    };

    // Header (6 bytes): L_pred(i16 LE), L_idx(u8), R_pred(i16 LE), R_idx(u8)
    let mut out = Vec::with_capacity(6 + frames);
    out.extend_from_slice(&(left.predictor as i16).to_le_bytes());
    out.push(left.step_index as u8);
    out.extend_from_slice(&(right.predictor as i16).to_le_bytes());
    out.push(right.step_index as u8);

    // Each remaining stereo frame packs L nibble (low 4 bits) + R nibble (high 4 bits) into 1 byte.
    for i in 1..frames {
        let ln = left.encode_sample(samples[i * 2]);
        let rn = right.encode_sample(samples[i * 2 + 1]);
        out.push((ln & 0x0F) | ((rn & 0x0F) << 4));
    }
    out
}

pub fn decode_stereo_packet(data: &[u8]) -> Vec<i16> {
    if data.len() < 6 {
        return Vec::new();
    }
    let l_pred = i16::from_le_bytes([data[0], data[1]]);
    let l_idx = (data[2] as i32).clamp(0, 88);
    let r_pred = i16::from_le_bytes([data[3], data[4]]);
    let r_idx = (data[5] as i32).clamp(0, 88);

    let mut left = ChannelState {
        predictor: l_pred as i32,
        step_index: l_idx,
    };
    let mut right = ChannelState {
        predictor: r_pred as i32,
        step_index: r_idx,
    };

    let frames = 1 + (data.len() - 6);
    let mut out = Vec::with_capacity(frames * 2);
    out.push(l_pred);
    out.push(r_pred);

    for &byte in &data[6..] {
        let ln = byte & 0x0F;
        let rn = (byte >> 4) & 0x0F;
        out.push(left.decode_nibble(ln));
        out.push(right.decode_nibble(rn));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_stereo_roundtrip_sine() {
        let mut samples = Vec::new();
        for i in 0..480 {
            let t = i as f32 / 48000.0;
            let l = (f32::sin(2.0 * std::f32::consts::PI * 440.0 * t) * 18000.0) as i16;
            let r = (f32::sin(2.0 * std::f32::consts::PI * 880.0 * t) * 14000.0) as i16;
            samples.push(l);
            samples.push(r);
        }
        let encoded = encode_stereo_packet(&samples);
        assert!(encoded.len() < samples.len() * 2 / 3);
        let decoded = decode_stereo_packet(&encoded);
        assert_eq!(decoded.len(), samples.len());
    }
}
