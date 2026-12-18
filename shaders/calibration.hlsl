// DisplayStretch - procedural calibration pattern pixel shader (SM 5.0).
//
// No egui / UI framework is mounted on the secondary output. Every line,
// the adjustable center reference box, its inscribed ellipse (a circle on the
// physically corrected LED wall) and the optional four-point handles are drawn
// analytically here. All "SDR" reference intensities are scaled by the target
// display's Windows SDR white level when the swap chain is HDR scRGB, so
// reference lines never become over-bright relative to SDR white.

cbuffer CalibrationConstants : register(b0)
{
    row_major float4x4 pattern_inv; // output raster uv -> oriented source q
    float4 active_uv;               // x, y, width, height of effective region (normalized)
    float2 dst_size;                // output raster pixels
    float  sdr_white_scale;         // SDR white nits / 80 (scRGB code for reference white)
    uint   output_is_hdr;           // 1 = scRGB FP16 output
    float  ref_aspect;              // center reference box width/height in raster pixels
    uint   perspective_enabled;
    uint   selected_handle;         // 0..3, or 0xffffffff for none
    uint   rotation;
    float4 quad[4];                 // TL, TR, BR, BL destination points, normalized output uv
};

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0; // top-left-origin output raster uv
};

float3 SdrColor(float3 color)
{
    // In HDR output, SDR white is at 1.0 * (sdr_white_nits / 80) in scRGB.
    // In SDR output the scale is 1.0. Black stays exactly black.
    return color * ((output_is_hdr != 0) ? sdr_white_scale : 1.0);
}

// Soft-edged line mask: 1 inside |d| < half_width, 0 outside. d is in pixels.
float Band(float d, float half_width)
{
    return 1.0 - smoothstep(half_width - 0.75, half_width + 0.75, d);
}

// High-contrast double stroke: a dark halo followed by a bright core. This is
// readable on both very bright captured content and dark calibration fills.
float3 DoubleStroke(float3 base, float d, float core, float halo, float3 bright, float3 dark)
{
    base = lerp(base, dark, Band(d, halo));
    base = lerp(base, bright, Band(d, core));
    return base;
}

float SegmentDistance(float2 p, float2 a, float2 b)
{
    float2 ab = b - a;
    float denom = max(dot(ab, ab), 1.0e-6);
    float t = saturate(dot(p - a, ab) / denom);
    return length(p - (a + ab * t));
}

// Single line 上（UP） in source space. Analytic strokes keep it sharp on
// high-DPI outputs without a font texture or a window over the calibration layer.
float UpLabelDistance(float2 p)
{
    float d = SegmentDistance(p, float2(-1.51, -0.48), float2(-1.51, 0.45));
    d = min(d, SegmentDistance(p, float2(-1.51, -0.12), float2(-1.12, -0.12)));
    d = min(d, SegmentDistance(p, float2(-1.97, 0.45), float2(-1.03, 0.45)));

    // Parentheses, clipped to short circular arcs.
    float2 bracket = float2(abs(p.x - 0.52) - 0.53, p.y);
    d = min(d, max(max(abs(length(bracket) - 0.83), -bracket.x), abs(p.y) - 0.56));

    // U has straight stems tangent to a lower semicircle.
    float2 u = float2(p.x - 0.04, p.y - 0.15);
    d = min(d, u.y > 0.0 ? abs(length(u) - 0.30) :
        SegmentDistance(float2(abs(u.x), u.y), float2(0.30, -0.60), float2(0.30, 0.0)));

    // P has a straight stem and a half-round bowl.
    d = min(d, SegmentDistance(p, float2(0.67, -0.45), float2(0.67, 0.45)));
    float2 bowl = p - float2(1.01, -0.19);
    return min(d, bowl.x > 0.0 ? abs(length(bowl) - 0.26) :
        SegmentDistance(float2(bowl.x, abs(bowl.y)), float2(-0.34, 0.26), float2(0, 0.26)));
}

float4 PSCalibration(VSOut input) : SV_Target
{
    float2 uv = input.uv;
    float2 px = uv * dst_size;

    float3 white  = SdrColor(float3(1.00, 1.00, 1.00));
    float3 dark   = SdrColor(float3(0.00, 0.00, 0.00));
    float3 accent = SdrColor(float3(0.20, 0.72, 1.00));
    float3 orange = SdrColor(float3(1.00, 0.60, 0.12));
    float3 grid_c = SdrColor(float3(0.46, 0.56, 0.68));

    // Outside the pattern/effective area is a neutral near-black, never a
    // captured desktop frame.
    float3 color = SdrColor(float3(0.016, 0.019, 0.024));

    float active_w = max(active_uv.z * dst_size.x, 1.0);
    float active_h = max(active_uv.w * dst_size.y, 1.0);
    float2 active_origin_px = active_uv.xy * dst_size;
    float2 active_end_px = (active_uv.xy + active_uv.zw) * dst_size;

    // ---- Pattern inside the active region or the perspective quad ---------
    float4 qh4 = mul(pattern_inv, float4(uv, 1.0, 0.0));
    float3 qh = qh4.xyz;
    float2 q = qh.xy / (abs(qh.z) < 1.0e-8 ? 1.0e-8 : qh.z);
    bool in_pattern = (qh.z > 0.0) && (q.x >= 0.0) && (q.x <= 1.0) && (q.y >= 0.0) && (q.y <= 1.0);

    // fwidth(q) would be wrong across the quad edge; the pattern geometry is
    // expressed in effective area pixels, which is stable in both mappings.
    if (in_pattern)
    {
        color = SdrColor(float3(0.050, 0.060, 0.078));

        // Subtle 1/8 grid in q space. Convert the q-space distance to pixels.
        float2 grid_dist = abs(frac(q * 8.0 + 0.5) - 0.5) / 8.0 * float2(active_w, active_h);
        float grid_d = min(grid_dist.x, grid_dist.y);
        color = DoubleStroke(color, grid_d, 0.8, 2.2, grid_c, dark);

        // Adjustable center reference box. Its raster width/height equals
        // ref_aspect; when ref_aspect = 1/k it appears square on the LED wall.
        float aspect = max(ref_aspect, 0.01);
        float box_w = min(0.62 * active_w, 0.58 * active_h * aspect);
        float box_h = box_w / aspect;
        float2 box_half_uv = float2(box_w / active_w, box_h / active_h) * 0.5;
        float2 dbox = (abs(q - 0.5) - box_half_uv) * float2(active_w, active_h);
        // Chebyshev distance to the axis-aligned rectangle boundary, in pixels.
        float rect_d = abs(max(dbox.x, dbox.y));
        color = DoubleStroke(color, rect_d, 2.2, 5.2, white, dark);

        // Inscribed ellipse. In raster space this is an ellipse whenever the
        // reference aspect differs from 1; after the LED's horizontal stretch
        // k it becomes a physical circle. This is the primary visual check for k.
        float2 e = (q - 0.5) / max(box_half_uv, float2(1.0e-5, 1.0e-5));
        float ellipse_r = length(e);
        float min_half = min(box_w, box_h) * 0.5;
        float ellipse_d = abs(ellipse_r - 1.0) * min_half;
        color = DoubleStroke(color, ellipse_d, 2.2, 5.2, white, dark);

        // Small center cross in warm color, also double-stroked.
        float half_cross = min(box_w, box_h) * 0.085;
        float2 cp = (q - 0.5) * float2(active_w, active_h);
        float cross_h = SegmentDistance(cp, float2(-half_cross, 0.0), float2(half_cross, 0.0));
        float cross_v = SegmentDistance(cp, float2(0.0, -half_cross), float2(0.0, half_cross));
        float cross_d = min(cross_h, cross_v);
        color = DoubleStroke(color, cross_d, 1.6, 4.0, orange, dark);

        // Only the source label rotates. The reference geometry and the
        // draggable points remain aligned to the physical output.
        float2 source = (rotation == 1u) ? float2(q.y, 1.0 - q.x) :
                        (rotation == 2u) ? 1.0 - q :
                        (rotation == 3u) ? float2(1.0 - q.y, q.x) : q;
        float2 extent = (rotation & 1u) ? float2(active_h, active_w) : float2(active_w, active_h);
        float height = min(extent.y * 0.060, extent.x * 0.14);
        float2 label = (source - float2(0.5, 0.0625)) * extent / max(height, 1.0);
        if (abs(label.x) < 2.2 && abs(label.y) < 0.84)
        {
            float stroke = UpLabelDistance(label) * height;
            color = DoubleStroke(color, stroke, height * 0.063, height * 0.115, orange, dark);
        }
    }

    // ---- High-contrast double-stroked reference lines on active edges -----
    float2 tl = active_uv.xy * dst_size;
    float2 tr = float2(active_end_px.x, active_uv.y * dst_size.y);
    float2 br = active_end_px;
    float2 bl = float2(active_uv.x * dst_size.x, active_end_px.y);
    float edge_d = min(
        min(SegmentDistance(px, tl, tr), SegmentDistance(px, tr, br)),
        min(SegmentDistance(px, br, bl), SegmentDistance(px, bl, tl))
    );
    color = DoubleStroke(color, edge_d, 2.6, 6.4, white, dark);

    // ---- Optional four-point perspective overlay -------------------------
    if (perspective_enabled != 0)
    {
        for (int i = 0; i < 4; i++)
        {
            float2 a = quad[i].xy * dst_size;
            float2 b = quad[(i + 1) & 3].xy * dst_size;
            float d = SegmentDistance(px, a, b);
            float3 line_color = ((selected_handle == (uint)i) ? orange : accent);
            color = DoubleStroke(color, d, 1.8, 4.8, line_color, dark);
        }

        for (int j = 0; j < 4; j++)
        {
            float2 center = quad[j].xy * dst_size;
            float d = length(px - center);
            float scale = (selected_handle == (uint)j) ? 1.28 : 1.0;
            color = lerp(color, dark, Band(d, 16.0 * scale));
            color = lerp(color, accent, Band(d, 13.0 * scale));
            color = lerp(color, (selected_handle == (uint)j) ? orange : white, Band(d, 7.8 * scale));
        }
    }

    return float4(color, 1.0);
}
