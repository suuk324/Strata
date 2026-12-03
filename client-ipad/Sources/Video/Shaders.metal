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

struct ColorParams {
    uint fullRange;
    uint isHdr10;
};

struct CursorUniform {
    float2 centerNdc;
    float2 halfSizeNdc;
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
    texture2d<float, access::sample> cbcrTex [[texture(1)]],
    constant ColorParams &params [[buffer(0)]]
) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float y = yTex.sample(s, in.texCoord).r;
    float2 cbcr = cbcrTex.sample(s, in.texCoord).rg - float2(0.5, 0.5);

    if (params.isHdr10 != 0u) {
        // BT.2020 YCbCr -> RGB (PQ HDR10)
        float yVal = (params.fullRange != 0u) ? y : ((y - (16.0 / 255.0)) * (255.0 / 219.0));
        float2 cVal = (params.fullRange != 0u) ? cbcr : (cbcr * (255.0 / 224.0));
        float r = yVal + 1.4746 * cVal.y;
        float g = yVal - 0.16455 * cVal.x - 0.57135 * cVal.y;
        float b = yVal + 1.8814 * cVal.x;
        return float4(saturate(float3(r, g, b)), 1.0);
    }

    float yVal;
    float2 cVal;
    if (params.fullRange != 0u) {
        // Explicit BT.709 Full-Range (0..255): zero washed-out blacks or grey text
        yVal = y;
        cVal = cbcr;
    } else {
        // Explicit BT.709 Video/Studio-Range (16..235)
        yVal = (y - (16.0 / 255.0)) * (255.0 / 219.0);
        cVal = cbcr * (255.0 / 224.0);
    }

    float r = yVal + 1.5748 * cVal.y;
    float g = yVal - 0.1873 * cVal.x - 0.4681 * cVal.y;
    float b = yVal + 1.8556 * cVal.x;

    return float4(saturate(float3(r, g, b)), 1.0);
}

// MARK: - Independent 120Hz Hardware Cursor Layer

vertex VertexOut luma_cursor_vertex(uint vid [[vertex_id]], constant CursorUniform &cu [[buffer(0)]]) {
    const float2 offsets[4] = {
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
    float2 p = cu.centerNdc + offsets[vid] * cu.halfSizeNdc;
    out.position = float4(p, 0.0, 1.0);
    out.texCoord = texCoords[vid];
    return out;
}

fragment float4 luma_cursor_fragment(
    VertexOut in [[stage_in]],
    texture2d<float, access::sample> cursorTex [[texture(0)]]
) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    return cursorTex.sample(s, in.texCoord);
}
