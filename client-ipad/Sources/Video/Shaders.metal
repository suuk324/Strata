#include <metal_stdlib>
using namespace metal;

struct VertexOut {
    float4 position [[position]];
    float2 texCoord;
};

struct ViewTransform {
    float2 scale;
    float2 offset;
};

vertex VertexOut luma_vertex(uint vid [[vertex_id]], constant ViewTransform &xf [[buffer(0)]]) {
    const float2 positions[4] = {
        float2(-1.0, -1.0),
        float2( 1.0, -1.0),
        float2(-1.0,  1.0),
        float2( 1.0,  1.0)
    };
    const float2 texCoords[4] = {
        float2(0.0, 1.0),
        float2(1.0, 1.0),
        float2(0.0, 0.0),
        float2(1.0, 0.0)
    };

    VertexOut out;
    float2 p = positions[vid] * xf.scale + xf.offset;
    out.position = float4(p, 0.0, 1.0);
    out.texCoord = texCoords[vid];
    return out;
}

fragment float4 luma_nv12_fragment(
    VertexOut in [[stage_in]],
    texture2d<float, access::sample> yTex [[texture(0)]],
    texture2d<float, access::sample> cbcrTex [[texture(1)]]
) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float y = yTex.sample(s, in.texCoord).r;
    float2 cbcr = cbcrTex.sample(s, in.texCoord).rg - float2(0.5, 0.5);

    // BT.709 video-range YCbCr -> sRGB
    float yScaled = (y - (16.0 / 255.0)) * (255.0 / 219.0);
    float r = yScaled + 1.5748 * cbcr.y;
    float g = yScaled - 0.1873 * cbcr.x - 0.4681 * cbcr.y;
    float b = yScaled + 1.8556 * cbcr.x;

    return float4(saturate(float3(r, g, b)), 1.0);
}
