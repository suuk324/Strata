//! Annex-B NAL unit inspector and parameter-set (VPS/SPS/PPS) cache.
//!
//! Guarantees every IDR / recovery keyframe fed into Media Foundation or NVDEC
//! carries complete upstream sequence parameter sets so the first decoded frame
//! and resolution-switch keyframes never stall or output a black frame.

use std::borrow::Cow;

use lumadesk_proto::media::VideoCodecId;

#[derive(Debug, Default, Clone)]
pub struct AnnexBCache {
    codec: Option<VideoCodecId>,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    seen_keyframe: bool,
}

impl AnnexBCache {
    pub fn reset(&mut self) {
        self.vps = None;
        self.sps = None;
        self.pps = None;
        self.seen_keyframe = false;
    }

    pub fn has_parameter_sets(&self, codec: VideoCodecId) -> bool {
        match codec {
            VideoCodecId::H264 => self.sps.is_some() && self.pps.is_some(),
            VideoCodecId::Hevc => self.vps.is_some() && self.sps.is_some() && self.pps.is_some(),
        }
    }

    pub fn parameter_sets_annex_b(&self, codec: VideoCodecId) -> Vec<u8> {
        let mut out = Vec::new();
        if codec == VideoCodecId::Hevc {
            if let Some(vps) = &self.vps {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(vps);
            }
        }
        if let Some(sps) = &self.sps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(sps);
        }
        if let Some(pps) = &self.pps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(pps);
        }
        out
    }

    /// Updates cached parameter sets and ensures keyframes carry VPS/SPS/PPS in Annex-B order.
    pub fn prepare_frame<'a>(
        &mut self,
        codec: VideoCodecId,
        data: &'a [u8],
        keyframe_hint: bool,
    ) -> Cow<'a, [u8]> {
        if self.codec != Some(codec) {
            self.reset();
            self.codec = Some(codec);
        }
        if data.is_empty() {
            return Cow::Borrowed(data);
        }

        let mut has_vps = false;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = keyframe_hint;

        for nalu in iter_annex_b_nalus(data) {
            if nalu.is_empty() {
                continue;
            }
            match codec {
                VideoCodecId::H264 => match nalu[0] & 0x1F {
                    7 => {
                        has_sps = true;
                        self.sps = Some(nalu.to_vec());
                    }
                    8 => {
                        has_pps = true;
                        self.pps = Some(nalu.to_vec());
                    }
                    5 => has_idr = true,
                    _ => {}
                },
                VideoCodecId::Hevc => {
                    if nalu.len() >= 2 {
                        match (nalu[0] >> 1) & 0x3F {
                            32 => {
                                has_vps = true;
                                self.vps = Some(nalu.to_vec());
                            }
                            33 => {
                                has_sps = true;
                                self.sps = Some(nalu.to_vec());
                            }
                            34 => {
                                has_pps = true;
                                self.pps = Some(nalu.to_vec());
                            }
                            16..=21 => has_idr = true,
                            _ => {}
                        }
                    }
                }
            }
        }

        if has_idr {
            self.seen_keyframe = true;
        }

        let missing_ps = match codec {
            VideoCodecId::H264 => !has_sps || !has_pps,
            VideoCodecId::Hevc => !has_vps || !has_sps || !has_pps,
        };

        if (has_idr || !self.seen_keyframe) && missing_ps {
            let mut patched = Vec::with_capacity(data.len() + 256);
            if codec == VideoCodecId::Hevc && !has_vps {
                if let Some(vps) = &self.vps {
                    patched.extend_from_slice(&[0, 0, 0, 1]);
                    patched.extend_from_slice(vps);
                }
            }
            if !has_sps {
                if let Some(sps) = &self.sps {
                    patched.extend_from_slice(&[0, 0, 0, 1]);
                    patched.extend_from_slice(sps);
                }
            }
            if !has_pps {
                if let Some(pps) = &self.pps {
                    patched.extend_from_slice(&[0, 0, 0, 1]);
                    patched.extend_from_slice(pps);
                }
            }
            if !patched.is_empty() {
                patched.extend_from_slice(data);
                return Cow::Owned(patched);
            }
        }

        Cow::Borrowed(data)
    }
}

/// Returns true if an Annex-B access unit contains an IDR/IRAP picture.
pub fn is_annex_b_keyframe(codec: VideoCodecId, data: &[u8]) -> bool {
    iter_annex_b_nalus(data).any(|nalu| match codec {
        VideoCodecId::H264 => !nalu.is_empty() && (nalu[0] & 0x1F) == 5,
        VideoCodecId::Hevc => {
            nalu.len() >= 2 && matches!((nalu[0] >> 1) & 0x3F, 16..=21)
        }
    })
}

/// Iterates raw NALU payloads (without start code bytes) inside an Annex-B bitstream.
pub fn iter_annex_b_nalus(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    AnnexBIter { data, pos: 0 }
}

struct AnnexBIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Iterator for AnnexBIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        let (_, nalu_start) = find_start_code(self.data, self.pos)?;
        let next_start = find_start_code(self.data, nalu_start)
            .map_or(self.data.len(), |(idx, _)| idx);
        self.pos = next_start;
        Some(&self.data[nalu_start..next_start])
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, i + 3));
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, i + 4));
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepends_cached_h264_sps_and_pps_to_idr_without_inline_headers() {
        let mut cache = AnnexBCache::default();
        let sps_pps_idr = [
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, // SPS
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, // IDR
        ];
        assert!(matches!(
            cache.prepare_frame(VideoCodecId::H264, &sps_pps_idr, true),
            Cow::Borrowed(_)
        ));
        assert!(cache.has_parameter_sets(VideoCodecId::H264));

        // Second keyframe missing SPS/PPS must automatically get them prepended.
        let bare_idr = [0, 0, 1, 0x65, 0x11, 0x22];
        let out = cache.prepare_frame(VideoCodecId::H264, &bare_idr, false);
        assert!(matches!(out, Cow::Owned(_)));
        let nalus: Vec<u8> = iter_annex_b_nalus(&out).map(|n| n[0] & 0x1F).collect();
        assert_eq!(nalus, vec![7, 8, 5]);
    }

    #[test]
    fn caches_hevc_vps_sps_pps_and_passes_p_frames_zero_copy() {
        let mut cache = AnnexBCache::default();
        let first = [
            0, 0, 0, 1, 0x40, 0x01, 0x0C, // VPS (type 32)
            0, 0, 0, 1, 0x42, 0x01, 0x01, // SPS (type 33)
            0, 0, 0, 1, 0x44, 0x01, 0xC0, // PPS (type 34)
            0, 0, 0, 1, 0x26, 0x01, 0xAF, // IDR_W_RADL (type 19)
        ];
        assert!(matches!(
            cache.prepare_frame(VideoCodecId::Hevc, &first, true),
            Cow::Borrowed(_)
        ));

        let p_frame = [0, 0, 0, 1, 0x02, 0x01, 0xD0]; // TRAIL_R (type 1)
        assert!(matches!(
            cache.prepare_frame(VideoCodecId::Hevc, &p_frame, false),
            Cow::Borrowed(_)
        ));

        let bare_idr = [0, 0, 0, 1, 0x28, 0x01, 0x99]; // IDR_N_LP (type 20)
        let patched = cache.prepare_frame(VideoCodecId::Hevc, &bare_idr, true);
        let types: Vec<u8> = iter_annex_b_nalus(&patched)
            .map(|n| (n[0] >> 1) & 0x3F)
            .collect();
        assert_eq!(types, vec![32, 33, 34, 20]);
    }
}
