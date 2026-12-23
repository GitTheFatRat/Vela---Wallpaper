cbuffer PostConstants : register(b0) {
    float4 uv_a;           // (scale_x, scale_y, offset_x, offset_y)
    float4 color_params;   // (brightness, contrast, saturation, dim)
    float4 yuv_params;     // (is_nv12, is_bt601, full_range, 0.0)
    float4 sharpen_params; // (sharpness, texel_w, texel_h, 0.0)
    float4 reserved;       // (0, 0, 0, 0) for 16-byte aligned 80-byte constant buffer
};

SamplerState tex_sampler : register(s0);
Texture2D<float> tex_y : register(t0);
Texture2D<float2> tex_uv : register(t1);
Texture2D<float4> tex_rgba : register(t2);

struct VSOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

VSOut vs_main(uint vertex_id : SV_VertexID) {
    // Clockwise fullscreen triangle in D3D11 NDC: (-1,-1) -> (-1,3) -> (3,-1).
    float2 pos = float2(
        (vertex_id == 2) ? 3.0 : -1.0,
        (vertex_id == 1) ? 3.0 : -1.0
    );
    VSOut o;
    o.position = float4(pos, 0.0, 1.0);
    o.uv = float2(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5);
    return o;
}

float3 decode_nv12(float2 uv, float sharpness, float2 texel) {
    float2 clamped = clamp(uv, 0.0, 1.0);
    float y_raw = tex_y.SampleLevel(tex_sampler, clamped, 0.0);
    float s = clamp(sharpness, 0.0, 1.0);
    if (s > 0.001) {
        float2 dx = float2(texel.x, 0.0);
        float2 dy = float2(0.0, texel.y);
        float n = tex_y.SampleLevel(tex_sampler, clamp(clamped - dy, 0.0, 1.0), 0.0);
        float s_px = tex_y.SampleLevel(tex_sampler, clamp(clamped + dy, 0.0, 1.0), 0.0);
        float e = tex_y.SampleLevel(tex_sampler, clamp(clamped + dx, 0.0, 1.0), 0.0);
        float w = tex_y.SampleLevel(tex_sampler, clamp(clamped - dx, 0.0, 1.0), 0.0);
        float min_y = min(y_raw, min(min(n, s_px), min(e, w)));
        float max_y = max(y_raw, max(max(n, s_px), max(e, w)));
        float amp = sqrt(clamp(min(min_y, 1.0 - max_y) / max(max_y, 0.0001), 0.0, 1.0));
        float weight = -0.22 * s * amp;
        float sharp_y = (y_raw + (n + s_px + e + w) * weight) / max(1.0 + 4.0 * weight, 0.0001);
        float margin = 0.06 * s;
        y_raw = clamp(sharp_y, max(0.0, min_y - margin), min(1.0, max_y + margin));
    }

    float2 cbcr = tex_uv.SampleLevel(tex_sampler, clamped, 0.0);
    float full_range = yuv_params.z;
    float y = (full_range > 0.5) ? y_raw : (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
    float u = (full_range > 0.5) ? (cbcr.x - 128.0 / 255.0) : (cbcr.x - 128.0 / 255.0) * (255.0 / 224.0);
    float v = (full_range > 0.5) ? (cbcr.y - 128.0 / 255.0) : (cbcr.y - 128.0 / 255.0) * (255.0 / 224.0);

    float3 rgb;
    if (yuv_params.y > 0.5) {
        // BT.601
        rgb = float3(
            y + 1.4020 * v,
            y - 0.3441 * u - 0.7141 * v,
            y + 1.7720 * u
        );
    } else {
        // BT.709 (default HD/4K)
        rgb = float3(
            y + 1.5748 * v,
            y - 0.1873 * u - 0.4681 * v,
            y + 1.8556 * u
        );
    }
    return clamp(rgb, 0.0, 1.0);
}

float3 decode_rgba(float2 uv, float sharpness, float2 texel) {
    float2 clamped = clamp(uv, 0.0, 1.0);
    float3 c = tex_rgba.SampleLevel(tex_sampler, clamped, 0.0).rgb;
    float s = clamp(sharpness, 0.0, 1.0);
    if (s <= 0.001) {
        return c;
    }
    float2 dx = float2(texel.x, 0.0);
    float2 dy = float2(0.0, texel.y);
    float3 n = tex_rgba.SampleLevel(tex_sampler, clamp(clamped - dy, 0.0, 1.0), 0.0).rgb;
    float3 s_px = tex_rgba.SampleLevel(tex_sampler, clamp(clamped + dy, 0.0, 1.0), 0.0).rgb;
    float3 e = tex_rgba.SampleLevel(tex_sampler, clamp(clamped + dx, 0.0, 1.0), 0.0).rgb;
    float3 w = tex_rgba.SampleLevel(tex_sampler, clamp(clamped - dx, 0.0, 1.0), 0.0).rgb;
    float3 min_c = min(c, min(min(n, s_px), min(e, w)));
    float3 max_c = max(c, max(max(n, s_px), max(e, w)));
    float3 amp = sqrt(clamp(min(min_c, 1.0 - max_c) / max(max_c, 0.0001), 0.0, 1.0));
    float3 weight = -0.22 * s * amp;
    float3 sharp = (c + (n + s_px + e + w) * weight) / max(1.0 + 4.0 * weight, 0.0001);
    float3 margin = float3(0.06 * s, 0.06 * s, 0.06 * s);
    return clamp(sharp, max(0.0, min_c - margin), min(1.0, max_c + margin));
}

float4 ps_main(VSOut input) : SV_Target {
    float2 mapped = input.uv * uv_a.xy + uv_a.zw;
    if (mapped.x < 0.0 || mapped.x > 1.0 || mapped.y < 0.0 || mapped.y > 1.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    float sharpness = sharpen_params.x;
    float2 texel = sharpen_params.yz;
    float3 color = (yuv_params.x > 0.5)
        ? decode_nv12(mapped, sharpness, texel)
        : decode_rgba(mapped, sharpness, texel);

    float brightness = color_params.x;
    float contrast = color_params.y;
    float saturation = color_params.z;
    float dim = color_params.w;

    color += brightness;
    color = (color - 0.5) * contrast + 0.5;
    float luma = dot(color, float3(0.2126, 0.7152, 0.0722));
    color = lerp(luma.xxx, color, saturation);
    color *= clamp(1.0 - dim, 0.0, 1.0);
    return float4(clamp(color, 0.0, 1.0), 1.0);
}
