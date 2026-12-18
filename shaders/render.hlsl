// DisplayStretch - capture warp pixel shader (Shader Model 5.0).
//
// Coordinate convention
// ---------------------
// * `uv` is the normalized OUTPUT raster coordinate, top-left origin.
// * `q`  is the normalized ORIGINATED source canvas coordinate (virtual
//          desktop or captured content after rotation).
// * `inv_map` is a row-major 3x3 inverse mapping packed as a 4x4 matrix:
//          q_h = inv_map * [uv.x, uv.y, 1, 0].
//   The CPU builds it from the calibration margins, k, rotation, fit/fill
//   mode and optional four-point homography (see src/calibration.rs).
// * Pixels whose q falls outside [0,1]^2 are black bars. No capture frame is
//   ever copied through CPU memory: `source_tex` is the WGC D3D11 texture.

Texture2D<float4> source_tex : register(t0);

cbuffer RenderConstants : register(b0)
{
    row_major float4x4 inv_map;
    float2  src_size;        // captured texture size in pixels
    float2  dst_size;        // HDMI output size in pixels
    uint    rotation;        // 0,1,2,3 quarter-turns clockwise
    uint    filter_mode;     // 0 bilinear, 1 Catmull-Rom bicubic, 2 Lanczos3
    uint    source_is_hdr;   // 1 = WGC scRGB FP16, 0 = sRGB-encoded BGRA8
    uint    output_is_hdr;   // 1 = scRGB FP16 swap chain, 0 = SDR swap chain
    float   sdr_white_nits;  // Windows DISPLAYCONFIG_SDR_WHITE_LEVEL of target
    float   exposure;        // 1.0 in normal operation; HDR output only
    float2  _padding;
};

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0; // top-left-origin output raster uv
};

// D3D maps clip (-1, +1) to the top-left pixel. The position conversion
// below already inverts Y, so p is top-left-origin like WGC and mouse input.
VSOut VSMain(uint vertex_id : SV_VertexID)
{
    float2 p = float2((vertex_id << 1) & 2, vertex_id & 2);
    VSOut o;
    o.pos = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    o.uv = p;
    return o;
}

float3 SrgbToLinear(float3 c)
{
    c = saturate(c);
    return lerp(c / 12.92, pow((c + 0.055) / 1.055, 2.4), step(0.04045, c));
}

float3 LinearToSrgb(float3 c)
{
    c = saturate(c);
    return lerp(c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055, step(0.0031308, c));
}

float3 DecodeSourcePixel(float4 raw)
{
    float3 rgb = max(raw.rgb, 0.0);
    if (source_is_hdr != 0)
    {
        // WGC R16G16B16A16_FLOAT frames are scRGB linear; 1.0 = 80 nits.
        return rgb;
    }
    // BGRA8 WGC frames are display-referred sRGB. Linearize before filtering
    // so sharpening kernels operate on light intensity, not encoded values.
    return SrgbToLinear(rgb);
}

float3 LoadLinear(int2 pixel)
{
    int2 limit = int2(src_size) - 1;
    pixel = clamp(pixel, int2(0, 0), max(limit, int2(0, 0)));
    return DecodeSourcePixel(source_tex.Load(int3(pixel, 0)));
}

float CatmullRomWeight(float x)
{
    x = abs(x);
    if (x < 1.0) return (1.5 * x - 2.5) * x * x + 1.0;
    if (x < 2.0) return ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0;
    return 0.0;
}

float Sinc(float x)
{
    if (abs(x) < 1.0e-5) return 1.0;
    float px = 3.14159265358979323846 * x;
    return sin(px) / px;
}

float Lanczos3Weight(float x)
{
    x = abs(x);
    if (x >= 3.0) return 0.0;
    return Sinc(x) * Sinc(x / 3.0);
}

// Manual bilinear filtering in linear light. Four point loads (clamped at the
// edges) avoid a sampler object and keep the math identical for HDR and SDR.
float3 SampleBilinear(float2 uv)
{
    float2 pos = uv * src_size - 0.5;
    int2 base = int2(floor(pos));
    float2 f = frac(pos);
    float3 c00 = LoadLinear(base);
    float3 c10 = LoadLinear(base + int2(1, 0));
    float3 c01 = LoadLinear(base + int2(0, 1));
    float3 c11 = LoadLinear(base + int2(1, 1));
    return lerp(lerp(c00, c10, f.x), lerp(c01, c11, f.x), f.y);
}

// 4x4 Catmull-Rom (bicubic) reconstruction.
float3 SampleBicubic(float2 uv)
{
    float2 pos = uv * src_size - 0.5;
    int2 base = int2(floor(pos));
    float3 sum = 0.0;
    float weight_sum = 0.0;
    for (int y = -1; y <= 2; y++)
    {
        float wy = CatmullRomWeight(float(base.y + y) - pos.y);
        for (int x = -1; x <= 2; x++)
        {
            float wx = CatmullRomWeight(float(base.x + x) - pos.x);
            float w = wx * wy;
            sum += LoadLinear(base + int2(x, y)) * w;
            weight_sum += w;
        }
    }
    return max(sum / max(weight_sum, 1.0e-5), 0.0);
}

// 6x6 Lanczos3 reconstruction: sharper than bicubic, with controlled ringing.
float3 SampleLanczos(float2 uv)
{
    float2 pos = uv * src_size - 0.5;
    int2 base = int2(floor(pos));
    float3 sum = 0.0;
    float weight_sum = 0.0;
    for (int y = -2; y <= 3; y++)
    {
        float wy = Lanczos3Weight(float(base.y + y) - pos.y);
        for (int x = -2; x <= 3; x++)
        {
            float wx = Lanczos3Weight(float(base.x + x) - pos.x);
            float w = wx * wy;
            sum += LoadLinear(base + int2(x, y)) * w;
            weight_sum += w;
        }
    }
    return max(sum / max(weight_sum, 1.0e-5), 0.0);
}

float3 SampleSourceLinear(float2 uv)
{
    uv = saturate(uv);
    if (filter_mode == 0) return SampleBilinear(uv);
    if (filter_mode == 1) return SampleBicubic(uv);
    return SampleLanczos(uv);
}

// Inverse of the clockwise output rotation. q is a coordinate in the rotated
// (oriented) source canvas; the returned value samples the unrotated source.
//   90° CW:  output top-left comes from source bottom-left
//   270° CW: output top-left comes from source top-right
float2 RotateSourceUv(float2 q, uint rot)
{
    rot &= 3u;
    if (rot == 1u) return float2(q.y, 1.0 - q.x);
    if (rot == 2u) return float2(1.0 - q.x, 1.0 - q.y);
    if (rot == 3u) return float2(1.0 - q.y, q.x);
    return q;
}

float4 PSRender(VSOut input) : SV_Target
{
    float4 qh4 = mul(inv_map, float4(input.uv, 1.0, 0.0));
    float3 qh = qh4.xyz;
    if (abs(qh.z) < 1.0e-8)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float2 q = qh.xy / qh.z;
    if (q.x < 0.0 || q.x > 1.0 || q.y < 0.0 || q.y > 1.0)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    float2 src_uv = RotateSourceUv(q, rotation);
    float3 sampled_linear = SampleSourceLinear(src_uv);
    float white_scale = max(sdr_white_nits, 1.0) / 80.0; // nits -> scRGB code
    float3 result;

    if (output_is_hdr != 0)
    {
        if (source_is_hdr != 0)
        {
            // scRGB HDR passthrough: no gamma conversion, no SDR clipping.
            result = sampled_linear;
        }
        else
        {
            // SDR UI / captured SDR desktop: keep SDR reference white at the
            // Windows-configured white level inside scRGB output.
            result = sampled_linear * white_scale;
        }
        result = clamp(result * exposure, 0.0, 64.0);
    }
    else
    {
        if (source_is_hdr != 0)
        {
            // HDR source on an SDR-only target: normalize around diffuse white
            // and encode to sRGB. This is a deterministic fallback, not an HDR
            // pass-through. Clipping here is expected and reported in the UI.
            result = sampled_linear * (80.0 / max(sdr_white_nits, 1.0));
        }
        else
        {
            result = sampled_linear;
        }
        result = LinearToSrgb(clamp(result, 0.0, 1.0));
    }

    return float4(result, 1.0);
}
