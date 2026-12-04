use anyhow::{anyhow, Context, Result};
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::{
    Fxc::D3DCompile, ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Device3, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_RENDER_TARGET,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT, D3D11_RENDER_TARGET_VIEW_DESC1,
    D3D11_RENDER_TARGET_VIEW_DESC1_0, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SAMPLER_DESC,
    D3D11_TEX2D_RTV1, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_P010, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_SAMPLE_DESC,
};

const SOURCE: &str = r#"
Texture2D<float4> captured : register(t0);
SamplerState linearClamp : register(s0);
struct Vertex {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

Vertex vertex(uint index : SV_VertexID) {
    float2 corner = float2((index << 1) & 2, index & 2);
    Vertex result;
    result.position = float4(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    result.uv = corner;
    return result;
}

float3 samplePQ(float2 uv) {
    float3 rgb709 = captured.SampleLevel(linearClamp, uv, 0).rgb;
    // Convert linear scRGB (BT.709 primaries) to linear BT.2020 before clipping.
    const float3x3 to2020 = float3x3(
         0.627404, 0.329283, 0.043313,
         0.069097, 0.919540, 0.011363,
         0.016391, 0.088013, 0.895596
    );
    // Windows scRGB units are 80 nits. ST 2084 normalizes to 10,000 nits.
    float3 luminance = saturate(mul(to2020, rgb709) * (80.0 / 10000.0));
    float3 power = pow(luminance, 2610.0 / 16384.0);
    return pow((3424.0 / 4096.0 + (2413.0 / 128.0) * power)
               / (1.0 + (2392.0 / 128.0) * power), 2523.0 / 32.0);
}

float luma(float3 rgb) {
    return dot(rgb, float3(0.2627, 0.6780, 0.0593));
}

float yPlane(Vertex input) : SV_Target {
    return round(64.0 + 876.0 * luma(samplePQ(input.uv))) * (64.0 / 65535.0);
}

float2 uvPlane(Vertex input) : SV_Target {
    // One chroma sample per 2x2 luma block, horizontally left-sited and vertically centered.
    float2 left = input.uv - float2(ddx(input.uv.x) * 0.25, 0.0);
    float2 row = float2(0.0, ddy(input.uv.y) * 0.25);
    float3 rgb = (samplePQ(left - row) + samplePQ(left + row)) * 0.5;
    float y = luma(rgb);
    float2 chroma = float2((rgb.b - y) / 1.8814, (rgb.r - y) / 1.4746);
    return round(512.0 + 896.0 * chroma) * (64.0 / 65535.0);
}
"#;

fn compile_shader(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut messages: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("strata_hdr.hlsl"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut messages),
        )
        .with_context(|| {
            messages.map_or_else(
                || "unable to compile scRGB conversion shader".to_owned(),
                |blob| {
                    let bytes = std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    );
                    String::from_utf8_lossy(bytes)
                        .trim_end_matches('\0')
                        .to_owned()
                },
            )
        })?;
        let blob = code.context("shader compiler returned no bytecode")?;
        Ok(
            std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())
                .to_vec(),
        )
    }
}

struct PlanarSurface {
    texture: ID3D11Texture2D,
    luma: ID3D11RenderTargetView,
    chroma: ID3D11RenderTargetView,
}

/// Writes studio-range BT.2020/PQ directly into the GPU P010 planes.
pub(crate) struct HdrConversion {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    ring: Vec<PlanarSurface>,
    index: usize,
    size: (u32, u32),
}

impl HdrConversion {
    pub(crate) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let planar_device: ID3D11Device3 =
            device.cast().context("P010 requires D3D11.3 plane views")?;
        let vertex_code = compile_shader(s!("vertex"), s!("vs_5_0"))?;
        let luma_code = compile_shader(s!("yPlane"), s!("ps_5_0"))?;
        let chroma_code = compile_shader(s!("uvPlane"), s!("ps_5_0"))?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_P010,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        unsafe {
            let (mut vertex, mut luma, mut chroma) = (None, None, None);
            device.CreateVertexShader(&vertex_code, None, Some(&mut vertex))?;
            device.CreatePixelShader(&luma_code, None, Some(&mut luma))?;
            device.CreatePixelShader(&chroma_code, None, Some(&mut chroma))?;
            let mut sampler = None;
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                ..Default::default()
            };
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            let mut ring = Vec::with_capacity(4);
            for _ in 0..4 {
                let mut texture = None;
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.context("missing HDR P010 texture")?;
                let plane_view = |format: DXGI_FORMAT, plane| -> Result<ID3D11RenderTargetView> {
                    let desc = D3D11_RENDER_TARGET_VIEW_DESC1 {
                        Format: format,
                        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC1_0 {
                            Texture2D: D3D11_TEX2D_RTV1 {
                                MipSlice: 0,
                                PlaneSlice: plane,
                            },
                        },
                    };
                    let mut view = None;
                    planar_device.CreateRenderTargetView1(
                        &texture,
                        Some(&desc),
                        Some(&mut view),
                    )?;
                    Ok(view.context("missing P010 plane view")?.into())
                };
                let luma = plane_view(DXGI_FORMAT_R16_UNORM, 0)?;
                let chroma = plane_view(DXGI_FORMAT_R16G16_UNORM, 1)?;
                ring.push(PlanarSurface {
                    texture,
                    luma,
                    chroma,
                });
            }
            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                vertex: vertex.context("missing HDR vertex shader")?,
                luma: luma.context("missing HDR luma shader")?,
                chroma: chroma.context("missing HDR chroma shader")?,
                sampler: sampler.context("missing HDR sampler")?,
                ring,
                index: 0,
                size: (width, height),
            })
        }
    }

    pub(crate) fn convert(&mut self, source: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let frame = &self.ring[self.index];
        let (width, height) = self.size;
        let context = &self.context;
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            source.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
                return Err(anyhow!("HDR capture surface is not FP16"));
            }
            let mut source_view = None;
            self.device
                .CreateShaderResourceView(source, None, Some(&mut source_view))?;
            let input = [source_view];
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShaderResources(0, Some(&input));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            for (shader, target, w, h) in [
                (&self.luma, &frame.luma, width, height),
                (&self.chroma, &frame.chroma, width / 2, height / 2),
            ] {
                let viewport = D3D11_VIEWPORT {
                    Width: w as f32,
                    Height: h as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                };
                context.RSSetViewports(Some(&[viewport]));
                context.PSSetShader(shader, None);
                context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
                context.Draw(3, 0);
            }
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        self.index = (self.index + 1) % self.ring.len();
        Ok(frame.texture.clone())
    }
}
