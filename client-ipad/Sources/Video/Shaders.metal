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
    float edrHeadroom;
    uint chromaFlags;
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

static inline float3 pq_eotf_to_linear(float3 pq) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(max(pq, float3(0.0)), float3(1.0 / m2));
    float3 num = max(p - float3(c1), float3(0.0));
    float3 den = max(float3(c2) - float3(c3) * p, float3(1e-6));
    return pow(num / den, float3(1.0 / m1)); // 0..1 corresponds to 0..10000 nits
}

static inline float3 aces_filmic(float3 x) {
    float3 v = max(x, float3(0.0));
    return saturate((v * (2.51 * v + 0.03)) / (v * (2.43 * v + 0.59) + 0.14));
}

static inline float3 linear_to_srgb(float3 c) {
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, float3(0.0)), float3(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= float3(0.0031308));
}

// Signed Extended-sRGB transfer preserves Display P3 out-of-709 coordinates in `.rgba16Float`
static inline float3 extended_linear_to_srgb(float3 c) {
    float3 s = select(float3(-1.0), float3(1.0), c >= float3(0.0));
    float3 a = abs(c);
    float3 lo = a * 12.92;
    float3 hi = 1.055 * pow(max(a, float3(0.0)), float3(1.0 / 2.4)) - 0.055;
    return s * select(hi, lo, a <= float3(0.0031308));
}

fragment float4 luma_nv12_fragment(
    VertexOut in [[stage_in]],
    texture2d<float, access::sample> yTex [[texture(0)]],
    texture2d<float, access::sample> cbcrTex [[texture(1)]],
    texture2d<float, access::sample> crTex [[texture(2)]],
    constant ColorParams &params [[buffer(0)]]
) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    if ((params.chromaFlags & 4u) != 0u) {
        return float4(yTex.sample(s, in.texCoord).rgb, 1.0);
    }
    float y = yTex.sample(s, in.texCoord).r;
    float2 uv = cbcrTex.sample(s, in.texCoord).rg;
    if ((params.chromaFlags & 2u) != 0u) {
        uv.y = crTex.sample(s, in.texCoord).r;
    }

    if (params.isHdr10 != 0u) {
        // Stage 4 True 10-bit P010 BT.2020 SMPTE ST 2084 (PQ HDR10) -> Linear -> EDR / Tone-mapped sRGB
        // P010 stores the 10-bit code in the upper bits of each R16Unorm component.
        float yCode = y * (65535.0 / 64.0);
        float2 cCode = uv * (65535.0 / 64.0) - float2(512.0);
        float yVal = (params.fullRange != 0u) ? yCode / 1023.0 : (yCode - 64.0) / 876.0;
        float2 cVal = cCode / ((params.fullRange != 0u) ? 1023.0 : 896.0);
        float3 pqRgb = saturate(float3(
            yVal + 1.4746 * cVal.y,
            yVal - 0.16455 * cVal.x - 0.57135 * cVal.y,
            yVal + 1.8814 * cVal.x
        ));
        // Scale to SDR-white-relative nits (10000 nits / 203 nits reference white ~= 49.26)
        float3 lin2020 = pq_eotf_to_linear(pqRgb) * (10000.0 / 203.0);
        // BT.2020 linear -> Rec.709 / sRGB linear gamut matrix
        float3 lin709 = float3(
             1.6605 * lin2020.r - 0.5876 * lin2020.g - 0.0728 * lin2020.b,
            -0.1246 * lin2020.r + 1.1329 * lin2020.g - 0.0083 * lin2020.b,
            -0.0182 * lin2020.r - 0.1006 * lin2020.g + 1.1187 * lin2020.b
        );
        float headroom = max(params.edrHeadroom, 1.0);
        if (headroom > 1.08) {
            // Extended Dynamic Range (ProMotion / XDR OLED, extendedSRGB + Display P3):
            // Preserve reference white and compress highlights within the current EDR headroom.
            float peak = max(max(lin709.r, lin709.g), max(lin709.b, 0.0));
            float3 compressed = lin709;
            if (peak > 1.0) {
                float span = headroom - 1.0;
                float over = peak - 1.0;
                float mappedPeak = 1.0 + span * (over / (over + span));
                compressed = lin709 * (mappedPeak / max(peak, 1e-6));
            }
            return float4(extended_linear_to_srgb(max(compressed, float3(-0.35))), 1.0);
        }
        // Graceful ACES Filmic tone-mapping on SDR displays (zero washed-out highlights!)
        return float4(linear_to_srgb(aces_filmic(lin709)), 1.0);
    }

    float2 cbcr = uv - float2(0.5);
    float yVal;
    float2 cVal;
    if ((params.chromaFlags & 1u) != 0u) {
        float yCode = y * (65535.0 / 64.0);
        float2 cCode = uv * (65535.0 / 64.0) - float2(512.0);
        yVal = (params.fullRange != 0u) ? yCode / 1023.0 : (yCode - 64.0) / 876.0;
        cVal = cCode / ((params.fullRange != 0u) ? 1023.0 : 896.0);
    } else if (params.fullRange != 0u) {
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
