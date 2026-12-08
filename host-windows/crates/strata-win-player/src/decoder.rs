//! Unified GPU hardware video decoder orchestrating NVDEC (NVIDIA 4:4:4 / 10-bit fast path)
//! and Media Foundation D3D11VA (`MSH264DecoderMFT` / `HEVCVideoExtension` universal path).

use std::time::Instant;

use anyhow::Result;
use lumadesk_proto::media::VideoCodecId;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};

use crate::bitstream::AnnexBCache;
use crate::mf_decoder::MfD3D11Decoder;
use crate::nvdec::NvdecDecoder;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedPixelFormat {
    /// Semi-planar 8-bit 4:2:0 (`Y = R8_UNORM`, `UV = R8G8_UNORM`).
    Nv12,
    /// Semi-planar 10-bit 4:2:0 (`Y = R16_UNORM`, `UV = R16G16_UNORM`).
    P010,
    /// Planar 8-bit 4:4:4 (`Y/U/V = 3x R8_UNORM`).
    Yuv444,
    /// Planar 10-bit MSB-aligned 16-bit 4:4:4 (`Y/U/V = 3x R16_UNORM`).
    Yuv444P10,
}

pub enum DecodedSurface {
    /// GPU VRAM texture in `DXGI_FORMAT_NV12` or `DXGI_FORMAT_P010` with `D3D11_BIND_SHADER_RESOURCE`.
    Nv12OrP010 {
        texture: ID3D11Texture2D,
        format: DecodedPixelFormat,
    },
    /// Semi-planar 8-bit/10-bit 4:2:0 as separate Y (`R8`/`R16`) + UV (`R8G8`/`R16G16`) textures.
    Yuv420Planes {
        y: ID3D11Texture2D,
        uv: ID3D11Texture2D,
        format: DecodedPixelFormat,
    },
    /// Three GPU VRAM `R8_UNORM` or `R16_UNORM` textures (`D3D11_BIND_SHADER_RESOURCE`).
    Yuv444Planes {
        y: ID3D11Texture2D,
        u: ID3D11Texture2D,
        v: ID3D11Texture2D,
        format: DecodedPixelFormat,
    },
    /// System-memory fallback buffer when an MFT refuses DXGI surface sharing.
    CpuNv12 {
        data: Vec<u8>,
        stride: u32,
        tex_width: u32,
        tex_height: u32,
    },
}

pub struct DecodedFrame {
    pub surface: DecodedSurface,
    /// Active display width (excluding macroblock alignment padding).
    pub width: u32,
    /// Active display height (excluding macroblock alignment padding).
    pub height: u32,
    /// Underlying coded texture width.
    pub tex_width: u32,
    /// Underlying coded texture height.
    pub tex_height: u32,
    pub full_range: bool,
    pub hdr10: bool,
    pub yuv444: bool,
    pub backend: &'static str,
    pub decode_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderStreamConfig {
    pub codec: VideoCodecId,
    pub width: u32,
    pub height: u32,
    pub hdr10: bool,
    pub yuv444: bool,
    pub full_range: bool,
    /// Explicitly disables `nvcuvid.dll` fast path (for testing 4:2:0 MF D3D11 fallback).
    pub allow_nvdec: bool,
}

pub struct VideoDecoder {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    config: Option<DecoderStreamConfig>,
    bitstream: AnnexBCache,
    nvdec: Option<NvdecDecoder>,
    mf: Option<MfD3D11Decoder>,
    nvdec_failed: bool,
}

impl VideoDecoder {
    pub fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Self {
        Self {
            device,
            context,
            config: None,
            bitstream: AnnexBCache::default(),
            nvdec: None,
            mf: None,
            nvdec_failed: false,
        }
    }

    pub fn active_backend(&self) -> &'static str {
        if self.nvdec.is_some() {
            "NVDEC"
        } else if self.mf.is_some() {
            "MF-D3D11"
        } else {
            "Idle"
        }
    }

    pub fn reset(&mut self) {
        self.nvdec = None;
        self.mf = None;
        self.bitstream.reset();
        self.nvdec_failed = false;
    }

    pub fn decode_frame(
        &mut self,
        cfg: DecoderStreamConfig,
        annex_b: &[u8],
        keyframe: bool,
        pts_us: u64,
    ) -> Result<Option<DecodedFrame>> {
        let stream_changed = self.config.as_ref().is_none_or(|prev| {
            prev.codec != cfg.codec
                || prev.yuv444 != cfg.yuv444
                || prev.hdr10 != cfg.hdr10
                || prev.allow_nvdec != cfg.allow_nvdec
                || prev.width != cfg.width
                || prev.height != cfg.height
        });

        if stream_changed {
            // Rebuilding decoders on codec/chroma/bit-depth/NVDEC toggle guarantees clean state.
            // Preserve AnnexBCache only when stream geometry & pixel format remain identical.
            if self.config.is_some_and(|p| {
                p.codec != cfg.codec
                    || p.width != cfg.width
                    || p.height != cfg.height
                    || p.hdr10 != cfg.hdr10
                    || p.yuv444 != cfg.yuv444
            }) {
                self.bitstream.reset();
            }
            self.nvdec = None;
            self.mf = None;
            self.nvdec_failed = false;
            self.config = Some(cfg);
        }

        let prepared = self.bitstream.prepare_frame(cfg.codec, annex_b, keyframe);
        let start = Instant::now();

        // Fast path: NVDEC dynamically loaded from nvcuvid.dll when 4:4:4 is active (or NVDEC preferred).
        if cfg.allow_nvdec && !self.nvdec_failed && cfg.yuv444 {
            if self.nvdec.is_none() {
                match NvdecDecoder::try_new(
                    self.device.clone(),
                    self.context.clone(),
                    cfg.codec,
                    cfg.width.max(2),
                    cfg.height.max(2),
                    cfg.hdr10,
                    cfg.yuv444,
                ) {
                    Ok(dec) => self.nvdec = Some(dec),
                    Err(err) => {
                        tracing::warn!("NVDEC 4:4:4 fast path unavailable, falling back to MF D3D11VA: {err:#}");
                        self.nvdec_failed = true;
                    }
                }
            }

            if let Some(nvdec) = self.nvdec.as_mut() {
                match nvdec.decode(&prepared, pts_us, cfg.full_range, cfg.hdr10, cfg.yuv444) {
                    Ok(Some(mut frame)) => {
                        frame.decode_us = start.elapsed().as_micros() as u64;
                        return Ok(Some(frame));
                    }
                    Ok(None) => return Ok(None),
                    Err(err) => {
                        tracing::warn!("NVDEC decode error, falling back to MF D3D11VA: {err:#}");
                        self.nvdec = None;
                        self.nvdec_failed = true;
                    }
                }
            }
        }

        // Universal hardware path: ID3D11Device + IMFDXGIDeviceManager + MSH264DecoderMFT / HEVCVideoExtension MFT.
        if self.mf.is_none() {
            self.mf = Some(MfD3D11Decoder::new(
                self.device.clone(),
                self.context.clone(),
                cfg.codec,
                cfg.width.max(2),
                cfg.height.max(2),
                cfg.hdr10,
            )?);
        }

        if let Some(mf) = self.mf.as_mut() {
            if let Some(mut frame) = mf.decode(&prepared, pts_us, cfg.full_range, cfg.hdr10)? {
                frame.decode_us = start.elapsed().as_micros() as u64;
                return Ok(Some(frame));
            }
        }

        Ok(None)
    }
}
