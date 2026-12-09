//! Flip-Model D3D11/HDR10 renderer with BT.709 / BT.2020-PQ / YUV444 shaders
//! and 240Hz independent hardware cursor + HUD overlay quads.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Read;
use std::mem::size_of;
use std::ptr;
use std::time::Instant;

use anyhow::{anyhow, ensure, Context, Result};
use flate2::read::ZlibDecoder;
use strata_core::v5::session::CursorShape;
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, D3D11_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11Device3,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11ShaderResourceView1, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
    D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA,
    D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAP_WRITE_DISCARD,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SHADER_RESOURCE_VIEW_DESC1, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_SRV1,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain1,
    IDXGISwapChain3, DXGI_CREATE_FACTORY_FLAGS, DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, FillRect, GdiFlush, SelectObject, SetBkMode, SetTextColor, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_TOP, FF_DONTCARE, FW_SEMIBOLD,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::Foundation::{CloseHandle, HANDLE};

use crate::decoder::{DecodedFrame, DecodedPixelFormat, DecodedSurface};

const VIDEO_VS_HLSL: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};
cbuffer Params : register(b0) {
    float4 rectNorm;   // x, y, w, h in [0..1] viewport space
    float4 uvBounds;   // xy = max UV scale (disp / coded)
    uint   mode;       // 0=NV12, 1=P010, 2=YUV444, 3=RGBA
    uint   fullRange;  // 0=limited, 1=full
    uint   srcHdr10;   // 1 if BT.2020 PQ source
    uint   dstHdr10;   // 1 if R10G10B10A2 G2084 swapchain
};
VSOut main(uint id : SV_VertexID) {
    float2 quad = float2((id & 1) ? 1.0 : 0.0, (id & 2) ? 1.0 : 0.0);
    float2 p = rectNorm.xy + quad * rectNorm.zw;
    VSOut o;
    o.pos = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    o.uv  = quad * uvBounds.xy;
    return o;
}
"#;

const VIDEO_PS_HLSL: &str = r#"
Texture2D<float>  texY  : register(t0);
Texture2D<float2> texUV : register(t1);
Texture2D<float>  texV  : register(t2);
Texture2D<float4> texRGBA : register(t3);
SamplerState sampLinear : register(s0);
SamplerState sampPoint  : register(s1);

cbuffer Params : register(b0) {
    float4 rectNorm;
    float4 uvBounds;
    uint   mode;
    uint   fullRange;
    uint   srcHdr10;
    uint   dstHdr10;
};

float3 srgbToLinear(float3 c) {
    c = saturate(c);
    return (c <= 0.04045) ? (c / 12.92) : pow((c + 0.055) / 1.055, 2.4);
}

float3 linearToSrgb(float3 c) {
    c = saturate(c);
    return (c <= 0.0031308) ? (c * 12.92) : (1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

float3 pqToLinear(float3 pq) {
    pq = saturate(pq);
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(pq, 1.0 / m2);
    float3 num = max(p - c1, 0.0);
    float3 den = max(c2 - c3 * p, 1e-6);
    return pow(num / den, 1.0 / m1); // [0..1] where 1.0 = 10,000 nits
}

float3 linearToPq(float3 lin) {
    lin = saturate(lin);
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 y = pow(lin, m1);
    return pow((c1 + c2 * y) / (1.0 + c3 * y), m2);
}

float3 bt2020ToBt709(float3 c) {
    float r =  1.6604910 * c.r - 0.5876411 * c.g - 0.0728499 * c.b;
    float g = -0.1245505 * c.r + 1.1328999 * c.g - 0.0083494 * c.b;
    float b = -0.0181508 * c.r - 0.1005789 * c.g + 1.1187297 * c.b;
    return max(float3(r, g, b), 0.0);
}

float3 bt709ToBt2020(float3 c) {
    float r = 0.6274040 * c.r + 0.3292820 * c.g + 0.0433136 * c.b;
    float g = 0.0690970 * c.r + 0.9195400 * c.g + 0.0113612 * c.b;
    float b = 0.0163916 * c.r + 0.0880132 * c.g + 0.8955950 * c.b;
    return max(float3(r, g, b), 0.0);
}

float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    if (mode == 3) {
        // RGBA overlay (hardware cursor or HUD badge), already SDR sRGB + straight alpha.
        float4 c = texRGBA.Sample(sampLinear, uv);
        if (dstHdr10 != 0) {
            float3 lin = srgbToLinear(c.rgb) * (203.0 / 10000.0);
            c.rgb = linearToPq(bt709ToBt2020(lin));
        }
        return c;
    }

    float ySample;
    float cbSample;
    float crSample;

    if (mode == 2) {
        // YUV444: sample chroma at exact pixel centers using point or linear.
        ySample  = texY.Sample(sampPoint, uv);
        cbSample = texUV.Sample(sampPoint, uv).x;
        crSample = texV.Sample(sampPoint, uv);
    } else {
        ySample = texY.Sample(sampLinear, uv);
        float2 uvVal = texUV.Sample(sampLinear, uv);
        cbSample = uvVal.x;
        crSample = uvVal.y;
    }

    float Y;
    float Cb;
    float Cr;
    if (srcHdr10 != 0 || mode == 1) {
        // P010 stores 10-bit values in MSB of 16-bit: sample * 65535 / 64 / 1023
        float scale10 = (mode == 1) ? (65535.0 / (64.0 * 1023.0)) : 1.0;
        float yN  = ySample * scale10;
        float cbN = cbSample * scale10;
        float crN = crSample * scale10;
        if (fullRange != 0) {
            Y  = yN;
            Cb = cbN - (512.0 / 1023.0);
            Cr = crN - (512.0 / 1023.0);
        } else {
            Y  = (yN - (64.0 / 1023.0)) * (1023.0 / 876.0);
            Cb = (cbN - (512.0 / 1023.0)) * (1023.0 / 896.0);
            Cr = (crN - (512.0 / 1023.0)) * (1023.0 / 896.0);
        }
        // BT.2020 NCL YCbCr -> normalized PQ R'G'B'
        float3 pqRgb = float3(
            Y + 1.4746 * Cr,
            Y - 0.1645531268 * Cb - 0.5713531268 * Cr,
            Y + 1.8814 * Cb
        );
        pqRgb = saturate(pqRgb);
        if (dstHdr10 != 0) {
            return float4(pqRgb, 1.0);
        }
        // Tone-map BT.2020 PQ -> Linear SDR -> sRGB when presenting to SDR display
        float3 lin2020 = pqToLinear(pqRgb);
        float3 lin709  = bt2020ToBt709(lin2020) * (10000.0 / 250.0);
        float3 mapped  = lin709 / (1.0 + lin709);
        return float4(linearToSrgb(mapped), 1.0);
    } else {
        if (fullRange != 0) {
            Y  = ySample;
            Cb = cbSample - (128.0 / 255.0);
            Cr = crSample - (128.0 / 255.0);
        } else {
            Y  = (ySample - (16.0 / 255.0)) * (255.0 / 219.0);
            Cb = (cbSample - (128.0 / 255.0)) * (255.0 / 224.0);
            Cr = (crSample - (128.0 / 255.0)) * (255.0 / 224.0);
        }
        float3 rgb = saturate(float3(
            Y + 1.5748 * Cr,
            Y - 0.18732427 * Cb - 0.46812427 * Cr,
            Y + 1.8556 * Cb
        ));
        if (dstHdr10 != 0) {
            float3 lin = srgbToLinear(rgb) * (203.0 / 10000.0);
            return float4(linearToPq(bt709ToBt2020(lin)), 1.0);
        }
        return float4(rgb, 1.0);
    }
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderParams {
    rect_norm: [f32; 4],
    uv_bounds: [f32; 4],
    mode: u32,
    full_range: u32,
    src_hdr10: u32,
    dst_hdr10: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct VideoViewport {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub client_width: u32,
    pub client_height: u32,
}

impl VideoViewport {
    pub fn client_to_video_norm(&self, client_x: f32, client_y: f32) -> Option<(f32, f32)> {
        if self.width <= 1.0 || self.height <= 1.0 {
            return None;
        }
        let nx = ((client_x - self.left) / self.width).clamp(0.0, 1.0);
        let ny = ((client_y - self.top) / self.height).clamp(0.0, 1.0);
        Some((nx, ny))
    }
}

#[derive(Default, Clone)]
pub struct CursorOverlayState {
    pub x_norm: f32,
    pub y_norm: f32,
    pub visible: bool,
    pub shape_id: u64,
}

struct CachedCursorTexture {
    srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
    hotspot_x: u16,
    hotspot_y: u16,
}

struct CachedVideoSrvs {
    srv_y: ID3D11ShaderResourceView,
    srv_uv: Option<ID3D11ShaderResourceView>,
    srv_v: Option<ID3D11ShaderResourceView>,
    width: u32,
    height: u32,
    tex_width: u32,
    tex_height: u32,
    mode: u32,
    full_range: bool,
    src_hdr10: bool,
}

pub struct D3D11DeviceBundle {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

pub fn create_video_d3d11_device() -> Result<D3D11DeviceBundle> {
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .context("D3D11CreateDevice(VIDEO_SUPPORT | BGRA_SUPPORT) failed")?;
    }
    let device = device.context("null ID3D11Device")?;
    let context = context.context("null ID3D11DeviceContext")?;
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    Ok(D3D11DeviceBundle { device, context })
}

pub struct D3D11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain3,
    waitable_object: HANDLE,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    samp_linear: ID3D11SamplerState,
    samp_point: ID3D11SamplerState,
    blend_alpha: ID3D11BlendState,

    allow_tearing: bool,
    client_width: u32,
    client_height: u32,
    swap_format: DXGI_FORMAT,
    hdr10_output_active: bool,
    hdr10_supported_by_display: bool,
    force_hdr10_swapchain: bool,

    cpu_upload_y: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,
    cpu_upload_uv: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,

    last_video: Option<CachedVideoSrvs>,
    viewport: VideoViewport,

    cursor_cache: HashMap<u64, CachedCursorTexture>,
    cursor_state: CursorOverlayState,

    top_pill_srv: Option<(ID3D11ShaderResourceView, u32, u32)>,
    show_top_pill: bool,

    hud_srv: Option<(ID3D11ShaderResourceView, u32, u32)>,
    hud_enabled: bool,
    last_hud_text: String,

    pub last_present_us: u64,
    pub presented_frames: u64,
}

impl D3D11Renderer {
    pub fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        hwnd: HWND,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let width = width.max(2);
        let height = height.max(2);

        let dxgi_dev: IDXGIDevice = device.cast()?;
        let adapter: IDXGIAdapter = unsafe { dxgi_dev.GetAdapter()? };
        let factory2: IDXGIFactory2 = unsafe {
            adapter
                .GetParent::<IDXGIFactory2>()
                .or_else(|_| CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)))?
        };
        let _ = unsafe {
            factory2.MakeWindowAssociation(hwnd, windows::Win32::Graphics::Dxgi::DXGI_MWA_NO_ALT_ENTER)
        };
        let allow_tearing = factory2
            .cast::<IDXGIFactory5>()
            .ok()
            .and_then(|f5| {
                let mut val = BOOL(0);
                unsafe {
                    f5.CheckFeatureSupport(
                        DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                        (&mut val as *mut BOOL).cast(),
                        size_of::<BOOL>() as u32,
                    )
                    .ok()?;
                }
                Some(val.as_bool())
            })
            .unwrap_or(false);

        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
        if allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32;
        }

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags,
        };

        let sc1: IDXGISwapChain1 = unsafe {
            factory2
                .CreateSwapChainForHwnd(&device, hwnd, &sc_desc, None, None)
                .context("CreateSwapChainForHwnd(FLIP_DISCARD) failed")?
        };
        let swap_chain: IDXGISwapChain3 = sc1.cast()?;
        unsafe {
            let _ = swap_chain.SetMaximumFrameLatency(1);
            let _ = swap_chain.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        }
        let waitable_object = unsafe { swap_chain.GetFrameLatencyWaitableObject() };

        let mut hdr10_supported = false;
        unsafe {
            if let Ok(support) =
                swap_chain.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
            {
                hdr10_supported =
                    (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32) != 0;
            }
        }

        let vs_blob = compile_hlsl(VIDEO_VS_HLSL, "main", "vs_5_0")?;
        let ps_blob = compile_hlsl(VIDEO_PS_HLSL, "main", "ps_5_0")?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        unsafe {
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            device
                .CreateVertexShader(vs_bytes, None, Some(&mut vs))
                .context("CreateVertexShader failed")?;
            device
                .CreatePixelShader(ps_bytes, None, Some(&mut ps))
                .context("CreatePixelShader failed")?;
        }
        let vs = vs.context("null vs")?;
        let ps = ps.context("null ps")?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: ((size_of::<ShaderParams>() + 15) & !15) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cb: Option<ID3D11Buffer> = None;
        unsafe {
            device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;
        }
        let cb = cb.context("null constant buffer")?;

        let samp_linear = create_sampler(&device, D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
        let samp_point = create_sampler(&device, D3D11_FILTER_MIN_MAG_MIP_POINT)?;
        let blend_alpha = create_alpha_blend_state(&device)?;

        let mut renderer = Self {
            device,
            context,
            swap_chain,
            waitable_object,
            rtv: None,
            vs,
            ps,
            cb,
            samp_linear,
            samp_point,
            blend_alpha,
            allow_tearing,
            client_width: width,
            client_height: height,
            swap_format: DXGI_FORMAT_B8G8R8A8_UNORM,
            hdr10_output_active: false,
            hdr10_supported_by_display: hdr10_supported,
            force_hdr10_swapchain: false,
            cpu_upload_y: None,
            cpu_upload_uv: None,
            last_video: None,
            viewport: VideoViewport {
                left: 0.0,
                top: 0.0,
                width: width as f32,
                height: height as f32,
                client_width: width,
                client_height: height,
            },
            cursor_cache: HashMap::new(),
            cursor_state: CursorOverlayState::default(),
            top_pill_srv: None,
            show_top_pill: false,
            hud_srv: None,
            hud_enabled: false,
            last_hud_text: String::new(),
            last_present_us: 0,
            presented_frames: 0,
        };

        renderer.recreate_rtv()?;
        renderer.top_pill_srv = renderer.create_top_pill_texture().ok();
        Ok(renderer)
    }

    pub fn viewport(&self) -> VideoViewport {
        self.viewport
    }

    pub fn hdr10_output_active(&self) -> bool {
        self.hdr10_output_active
    }

    pub fn swap_chain_format(&self) -> DXGI_FORMAT {
        self.swap_format
    }

    /// Forces `R10G10B10A2_UNORM` + `G2084` swapchain when HDR10 stream arrives (useful for
    /// hardware verification even if the physical desktop monitor currently runs SDR).
    pub fn set_force_hdr10_swapchain(&mut self, force: bool) {
        self.force_hdr10_swapchain = force;
    }

    pub fn set_top_pill_visible(&mut self, visible: bool) {
        self.show_top_pill = visible;
    }

    pub fn set_hud_enabled(&mut self, enabled: bool) {
        self.hud_enabled = enabled;
    }

    pub fn update_hud_text(&mut self, text: &str) {
        if !self.hud_enabled || self.last_hud_text == text {
            return;
        }
        self.last_hud_text = text.to_string();
        if let Ok(srv) = self.rasterize_text_badge(text, 440, 58) {
            self.hud_srv = Some(srv);
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let w = width.max(2);
        let h = height.max(2);
        if w == self.client_width && h == self.client_height {
            return Ok(());
        }
        self.resize_swapchain(w, h, self.hdr10_output_active)
    }

    pub fn update_cursor_pos(&mut self, x_norm: f32, y_norm: f32, visible: bool, shape_id: u64) {
        self.cursor_state = CursorOverlayState {
            x_norm: x_norm.clamp(0.0, 1.0),
            y_norm: y_norm.clamp(0.0, 1.0),
            visible,
            shape_id,
        };
    }

    pub fn upload_cursor_shape(&mut self, shape: &CursorShape) -> Result<()> {
        if shape.width == 0 || shape.height == 0 || shape.rgba_deflate.is_empty() {
            return Ok(());
        }
        let mut decoder = ZlibDecoder::new(&shape.rgba_deflate[..]);
        let cw = u32::from(shape.width);
        let ch = u32::from(shape.height);
        let mut rgba = Vec::with_capacity((cw * ch * 4) as usize);
        decoder
            .read_to_end(&mut rgba)
            .context("Failed to inflate CursorShape RGBA")?;
        let expected = (cw as usize) * (ch as usize) * 4;
        if rgba.len() < expected {
            rgba.resize(expected, 0);
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: cw,
            Height: ch,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr().cast(),
            SysMemPitch: cw * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        }
        let tex = tex.context("null cursor texture")?;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        }
        if self.cursor_cache.len() > 64 {
            self.cursor_cache.clear();
        }
        self.cursor_cache.insert(
            u64::from(shape.id),
            CachedCursorTexture {
                srv: srv.context("null cursor SRV")?,
                width: cw,
                height: ch,
                hotspot_x: shape.hotspot_x.max(0) as u16,
                hotspot_y: shape.hotspot_y.max(0) as u16,
            },
        );
        Ok(())
    }

    /// Binds a decoded video frame as the active GPU scene and immediately presents.
    pub fn render_decoded_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        let want_hdr =
            frame.hdr10 && (self.hdr10_supported_by_display || self.force_hdr10_swapchain);
        if want_hdr != self.hdr10_output_active {
            let _ = self.resize_swapchain(self.client_width, self.client_height, want_hdr);
        }

        let srvs = self.build_video_srvs(frame)?;
        self.last_video = Some(srvs);
        self.present_cached()
    }

    /// Re-presents the cached last video frame plus updated 240Hz cursor / HUD overlay.
    pub fn present_cached(&mut self) -> Result<()> {
        let start = Instant::now();
        let Some(rtv) = self.rtv.as_ref() else {
            return Ok(());
        };

        if !self.waitable_object.is_invalid() {
            unsafe {
                let _ = WaitForSingleObjectEx(self.waitable_object, 16, false);
            }
        }

        let clear = [0.03f32, 0.04, 0.06, 1.0];
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.client_width as f32,
            Height: self.client_height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            self.context.ClearRenderTargetView(rtv, &clear);
            self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.context.RSSetViewports(Some(&[vp]));
            self.context
                .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context
                .PSSetSamplers(0, Some(&[Some(self.samp_linear.clone()), Some(self.samp_point.clone())]));
        }

        if let Some(video) = &self.last_video {
            self.viewport = compute_aspect_fit(
                self.client_width,
                self.client_height,
                video.width,
                video.height,
            );
            let rect_norm = [
                self.viewport.left / self.client_width as f32,
                self.viewport.top / self.client_height as f32,
                self.viewport.width / self.client_width as f32,
                self.viewport.height / self.client_height as f32,
            ];
            let uv_x = (video.width as f32 / video.tex_width.max(1) as f32).clamp(0.01, 1.0);
            let uv_y = (video.height as f32 / video.tex_height.max(1) as f32).clamp(0.01, 1.0);

            self.update_cb(ShaderParams {
                rect_norm,
                uv_bounds: [uv_x, uv_y, 0.0, 0.0],
                mode: video.mode,
                full_range: u32::from(video.full_range),
                src_hdr10: u32::from(video.src_hdr10),
                dst_hdr10: u32::from(self.hdr10_output_active),
            })?;

            let srvs = [
                Some(video.srv_y.clone()),
                video.srv_uv.clone(),
                video.srv_v.clone(),
                None,
            ];
            unsafe {
                self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
                self.context
                    .VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                self.context
                    .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                self.context.PSSetShaderResources(0, Some(&srvs));
                self.context.Draw(4, 0);
            }

            // 240Hz independent hardware cursor overlay
            if self.cursor_state.visible {
                if let Some(cur) = self.cursor_cache.get(&self.cursor_state.shape_id) {
                    let scale_x = self.viewport.width / video.width.max(1) as f32;
                    let scale_y = self.viewport.height / video.height.max(1) as f32;
                    let px = self.viewport.left + self.cursor_state.x_norm * self.viewport.width
                        - cur.hotspot_x as f32 * scale_x;
                    let py = self.viewport.top + self.cursor_state.y_norm * self.viewport.height
                        - cur.hotspot_y as f32 * scale_y;
                    let pw = cur.width as f32 * scale_x;
                    let ph = cur.height as f32 * scale_y;
                    self.draw_rgba_quad(&cur.srv, px, py, pw, ph)?;
                }
            }
        }

        // Subtle auto-hide hint pill at top-center
        if self.show_top_pill {
            if let Some((srv, w, h)) = self.top_pill_srv.clone() {
                let x = (self.client_width as f32 - w as f32) * 0.5;
                self.draw_rgba_quad(&srv, x, 6.0, w as f32, h as f32)?;
            }
        }

        // Live 500ms telemetry HUD badge at top-right
        if self.hud_enabled {
            if let Some((srv, w, h)) = self.hud_srv.clone() {
                let x = (self.client_width as f32 - w as f32 - 14.0).max(8.0);
                self.draw_rgba_quad(&srv, x, 14.0, w as f32, h as f32)?;
            }
        }

        // Unbind SRVs before flip
        unsafe {
            self.context
                .PSSetShaderResources(0, Some(&[None, None, None, None]));
        }

        let present_flags = if self.allow_tearing {
            DXGI_PRESENT_ALLOW_TEARING
        } else {
            DXGI_PRESENT(0)
        };
        let hr = unsafe { self.swap_chain.Present(0, present_flags) };
        if hr.is_err() {
            // Fallback without tearing flag if window is occluded/transitioning
            unsafe {
                let _ = self.swap_chain.Present(1, DXGI_PRESENT(0));
            }
        }

        self.last_present_us = start.elapsed().as_micros() as u64;
        self.presented_frames = self.presented_frames.saturating_add(1);
        Ok(())
    }

    fn draw_rgba_quad(
        &self,
        srv: &ID3D11ShaderResourceView,
        px: f32,
        py: f32,
        pw: f32,
        ph: f32,
    ) -> Result<()> {
        let cw = self.client_width as f32;
        let ch = self.client_height as f32;
        self.update_cb(ShaderParams {
            rect_norm: [px / cw, py / ch, pw / cw, ph / ch],
            uv_bounds: [1.0, 1.0, 0.0, 0.0],
            mode: 3,
            full_range: 1,
            src_hdr10: 0,
            dst_hdr10: u32::from(self.hdr10_output_active),
        })?;
        unsafe {
            self.context
                .OMSetBlendState(&self.blend_alpha, None, 0xFFFF_FFFF);
            self.context
                .PSSetShaderResources(3, Some(&[Some(srv.clone())]));
            self.context.Draw(4, 0);
        }
        Ok(())
    }

    fn update_cb(&self, params: ShaderParams) -> Result<()> {
        unsafe {
            let mut mapped = std::mem::zeroed();
            self.context
                .Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            ptr::copy_nonoverlapping(
                &params as *const ShaderParams,
                mapped.pData.cast::<ShaderParams>(),
                1,
            );
            self.context.Unmap(&self.cb, 0);
        }
        Ok(())
    }

    fn build_video_srvs(&mut self, frame: &DecodedFrame) -> Result<CachedVideoSrvs> {
        let dev3: ID3D11Device3 = self
            .device
            .cast()
            .context("ID3D11Device3 required for NV12/P010 plane SRVs")?;

        match &frame.surface {
            DecodedSurface::Nv12OrP010 { texture, format } => {
                let (y_fmt, uv_fmt, mode) = match format {
                    DecodedPixelFormat::P010 => {
                        (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, 1u32)
                    }
                    _ => (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, 0u32),
                };
                let srv_y = create_plane_srv(&dev3, texture, y_fmt, 0)?;
                let srv_uv = create_plane_srv(&dev3, texture, uv_fmt, 1)?;
                Ok(CachedVideoSrvs {
                    srv_y,
                    srv_uv: Some(srv_uv),
                    srv_v: None,
                    width: frame.width,
                    height: frame.height,
                    tex_width: frame.tex_width,
                    tex_height: frame.tex_height,
                    mode,
                    full_range: frame.full_range,
                    src_hdr10: frame.hdr10,
                })
            }
            DecodedSurface::Yuv420Planes { y, uv, format } => {
                let mode = if *format == DecodedPixelFormat::P010 { 1 } else { 0 };
                let mut srv_y: Option<ID3D11ShaderResourceView> = None;
                let mut srv_uv: Option<ID3D11ShaderResourceView> = None;
                unsafe {
                    self.device.CreateShaderResourceView(y, None, Some(&mut srv_y))?;
                    self.device.CreateShaderResourceView(uv, None, Some(&mut srv_uv))?;
                }
                Ok(CachedVideoSrvs {
                    srv_y: srv_y.context("null y srv")?,
                    srv_uv: Some(srv_uv.context("null uv srv")?),
                    srv_v: None,
                    width: frame.width,
                    height: frame.height,
                    tex_width: frame.tex_width,
                    tex_height: frame.tex_height,
                    mode,
                    full_range: frame.full_range,
                    src_hdr10: frame.hdr10,
                })
            }
            DecodedSurface::Yuv444Planes { y, u, v, .. } => {
                let mut srv_y: Option<ID3D11ShaderResourceView> = None;
                let mut srv_u: Option<ID3D11ShaderResourceView> = None;
                let mut srv_v: Option<ID3D11ShaderResourceView> = None;
                unsafe {
                    self.device.CreateShaderResourceView(y, None, Some(&mut srv_y))?;
                    self.device.CreateShaderResourceView(u, None, Some(&mut srv_u))?;
                    self.device.CreateShaderResourceView(v, None, Some(&mut srv_v))?;
                }
                Ok(CachedVideoSrvs {
                    srv_y: srv_y.context("null 444 Y SRV")?,
                    srv_uv: Some(srv_u.context("null 444 U SRV")?),
                    srv_v: Some(srv_v.context("null 444 V SRV")?),
                    width: frame.width,
                    height: frame.height,
                    tex_width: frame.tex_width,
                    tex_height: frame.tex_height,
                    mode: 2,
                    full_range: frame.full_range,
                    src_hdr10: frame.hdr10,
                })
            }
            DecodedSurface::CpuNv12 {
                data,
                stride,
                tex_width,
                tex_height,
            } => {
                let w = (*tex_width).max(2);
                let h = (*tex_height).max(2);
                let uv_w = w / 2;
                let uv_h = h / 2;
                let y_bytes = (*stride as usize) * (h as usize);
                ensure!(data.len() >= y_bytes, "CPU NV12 buffer truncated");

                let srv_y = Self::upload_dynamic_plane(
                    &self.device,
                    &self.context,
                    &mut self.cpu_upload_y,
                    w,
                    h,
                    DXGI_FORMAT_R8_UNORM,
                    &data[..y_bytes],
                    *stride,
                )?;
                let uv_slice = &data[y_bytes..];
                let srv_uv = Self::upload_dynamic_plane(
                    &self.device,
                    &self.context,
                    &mut self.cpu_upload_uv,
                    uv_w,
                    uv_h,
                    DXGI_FORMAT_R8G8_UNORM,
                    uv_slice,
                    *stride,
                )?;
                Ok(CachedVideoSrvs {
                    srv_y,
                    srv_uv: Some(srv_uv),
                    srv_v: None,
                    width: frame.width,
                    height: frame.height,
                    tex_width: w,
                    tex_height: h,
                    mode: 0,
                    full_range: frame.full_range,
                    src_hdr10: false,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_dynamic_plane(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        slot: &mut Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        src: &[u8],
        src_pitch: u32,
    ) -> Result<ID3D11ShaderResourceView> {
        let recreate = match slot {
            Some((_, _, w, h)) => *w != width || *h != height,
            None => true,
        };
        if recreate {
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
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            }
            let tex = tex.context("null dynamic upload tex")?;
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            unsafe {
                device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            }
            *slot = Some((tex, srv.context("null dynamic srv")?, width, height));
        }

        let (tex, srv, _, _) = slot.as_ref().unwrap();
        let row_bytes = match format {
            f if f == DXGI_FORMAT_R8G8_UNORM => (width * 2) as usize,
            _ => width as usize,
        };
        unsafe {
            let mut mapped = std::mem::zeroed();
            context.Map(tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            let dst_base = mapped.pData as *mut u8;
            let dst_pitch = mapped.RowPitch as usize;
            let copy_w = row_bytes.min(src_pitch as usize).min(dst_pitch);
            for row in 0..height as usize {
                let s_off = row * (src_pitch as usize);
                if s_off + copy_w <= src.len() {
                    ptr::copy_nonoverlapping(
                        src.as_ptr().add(s_off),
                        dst_base.add(row * dst_pitch),
                        copy_w,
                    );
                }
            }
            context.Unmap(tex, 0);
        }
        Ok(srv.clone())
    }

    fn resize_swapchain(&mut self, width: u32, height: u32, hdr10: bool) -> Result<()> {
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.rtv = None;
            self.context.Flush();
        }
        let target_fmt = if hdr10 {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
        if self.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32;
        }
        unsafe {
            if let Err(error) = self.swap_chain
                .ResizeBuffers(2, width, height, target_fmt, DXGI_SWAP_CHAIN_FLAG(flags as i32))
            {
                let _ = self.recreate_rtv();
                return Err(error).context("SwapChain::ResizeBuffers failed");
            }
            let cs = if hdr10 {
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            let _ = self.swap_chain.SetColorSpace1(cs);
        }
        self.client_width = width;
        self.client_height = height;
        self.swap_format = target_fmt;
        self.hdr10_output_active = hdr10;
        self.recreate_rtv()
    }

    fn recreate_rtv(&mut self) -> Result<()> {
        let back: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe {
            self.device
                .CreateRenderTargetView(&back, None, Some(&mut rtv))?;
        }
        self.rtv = Some(rtv.context("null RTV")?);
        Ok(())
    }

    fn create_top_pill_texture(&self) -> Result<(ID3D11ShaderResourceView, u32, u32)> {
        let (w, h) = (72u32, 5u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let edge = x < 2 || x + 2 >= w;
                rgba[idx] = 240;
                rgba[idx + 1] = 244;
                rgba[idx + 2] = 250;
                rgba[idx + 3] = if edge { 85 } else { 155 };
            }
        }
        self.create_rgba_srv(w, h, &rgba)
    }

    fn rasterize_text_badge(
        &self,
        text: &str,
        width: u32,
        height: u32,
    ) -> Result<(ID3D11ShaderResourceView, u32, u32)> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let dib = match CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(dib) => dib,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    return Err(error.into());
                }
            };
            let old_bmp = SelectObject(dc, dib);

            let bg_brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x001E1712));
            let rc = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            FillRect(dc, &rc, bg_brush);
            let _ = DeleteObject(bg_brush);

            let wide_face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(
                16,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                PCWSTR(wide_face.as_ptr()),
            );
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00F5EFE8));

            let mut text_rc = RECT {
                left: 12,
                top: 8,
                right: width as i32 - 12,
                bottom: height as i32 - 8,
            };
            let mut wide_text: Vec<u16> = text.encode_utf16().collect();
            let _ = DrawTextW(
                dc,
                &mut wide_text,
                &mut text_rc,
                DT_LEFT | DT_TOP | DT_NOPREFIX,
            );

            let _ = GdiFlush();
            if !bits.is_null() {
                let raw = std::slice::from_raw_parts(bits as *const u8, rgba.len());
                for (dst, src) in rgba.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
                    // Convert DIB BGRA -> RGBA + translucent backing alpha (218)
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = 216;
                }
            }

            SelectObject(dc, old_font);
            let _ = DeleteObject(font);
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(dib);
            let _ = DeleteDC(dc);
        }
        self.create_rgba_srv(width, height, &rgba)
    }

    fn create_rgba_srv(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(ID3D11ShaderResourceView, u32, u32)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        }
        let tex = tex.context("null rgba tex")?;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        }
        Ok((srv.context("null rgba srv")?, width, height))
    }
}

impl Drop for D3D11Renderer {
    fn drop(&mut self) {
        if !self.waitable_object.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.waitable_object);
            }
        }
    }
}

pub fn compute_aspect_fit(win_w: u32, win_h: u32, vid_w: u32, vid_h: u32) -> VideoViewport {
    let cw = win_w.max(1) as f32;
    let ch = win_h.max(1) as f32;
    let vw = vid_w.max(1) as f32;
    let vh = vid_h.max(1) as f32;
    let scale = (cw / vw).min(ch / vh);
    let draw_w = vw * scale;
    let draw_h = vh * scale;
    VideoViewport {
        left: (cw - draw_w) * 0.5,
        top: (ch - draw_h) * 0.5,
        width: draw_w,
        height: draw_h,
        client_width: win_w,
        client_height: win_h,
    }
}

fn compile_hlsl(src: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut entry_z = entry.as_bytes().to_vec();
    entry_z.push(0);
    let mut target_z = target.as_bytes().to_vec();
    target_z.push(0);
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let res = unsafe {
        D3DCompile(
            src.as_ptr().cast(),
            src.len(),
            None,
            None,
            None,
            PCSTR(entry_z.as_ptr()),
            PCSTR(target_z.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(e) = res {
        let msg = err
            .map(|b| unsafe {
                let s = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                String::from_utf8_lossy(s).into_owned()
            })
            .unwrap_or_default();
        return Err(anyhow!("D3DCompile({entry}, {target}) failed: {e}: {msg}"));
    }
    code.context("D3DCompile returned null blob")
}

fn create_sampler(
    device: &ID3D11Device,
    filter: windows::Win32::Graphics::Direct3D11::D3D11_FILTER,
) -> Result<ID3D11SamplerState> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut samp: Option<ID3D11SamplerState> = None;
    unsafe {
        device.CreateSamplerState(&desc, Some(&mut samp))?;
    }
    samp.context("null sampler")
}

fn create_alpha_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let rt = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: BOOL(1),
        SrcBlend: D3D11_BLEND_SRC_ALPHA,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let desc = D3D11_BLEND_DESC {
        AlphaToCoverageEnable: BOOL(0),
        IndependentBlendEnable: BOOL(0),
        RenderTarget: [rt; 8],
    };
    let mut state: Option<ID3D11BlendState> = None;
    unsafe {
        device.CreateBlendState(&desc, Some(&mut state))?;
    }
    state.context("null blend state")
}

fn create_plane_srv(
    device3: &ID3D11Device3,
    texture: &ID3D11Texture2D,
    format: DXGI_FORMAT,
    plane_slice: u32,
) -> Result<ID3D11ShaderResourceView> {
    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC1::default();
    desc.Format = format;
    desc.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D;
    desc.Anonymous.Texture2D = D3D11_TEX2D_SRV1 {
        MostDetailedMip: 0,
        MipLevels: 1,
        PlaneSlice: plane_slice,
    };
    let mut srv1: Option<ID3D11ShaderResourceView1> = None;
    unsafe {
        device3
            .CreateShaderResourceView1(texture, Some(&desc), Some(&mut srv1))
            .context("CreateShaderResourceView1 failed")?;
    }
    let srv1 = srv1.context("null SRV1")?;
    Ok(srv1.cast()?)
}
