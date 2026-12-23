struct PostUniforms {
    uv_a: vec4<f32>,
    uv_b: vec4<f32>,
    color_params: vec4<f32>,
    fx_params: vec4<f32>,
    sharpen_params: vec4<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: PostUniforms;
@group(0) @binding(1)
var tex_sampler: sampler;
@group(0) @binding(2)
var tex_a: texture_2d<f32>;
@group(0) @binding(3)
var tex_b: texture_2d<f32>;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let pos = positions[vertex_index];
    var out: VertexOut;
    out.position = vec4<f32>(pos, 0.0, 1.0);
    out.uv = vec2<f32>(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5);
    return out;
}

fn sample_with_transform(tex: texture_2d<f32>, uv: vec2<f32>, xform: vec4<f32>) -> vec3<f32> {
    let mapped = uv * xform.xy + xform.zw;
    let in_bounds = mapped.x >= 0.0 && mapped.x <= 1.0 && mapped.y >= 0.0 && mapped.y <= 1.0;
    let clamped = clamp(mapped, vec2<f32>(0.0), vec2<f32>(1.0));
    let rgb = textureSampleLevel(tex, tex_sampler, clamped, 0.0).rgb;
    return select(vec3<f32>(0.0), rgb, in_bounds);
}

fn linear_to_srgb_approx(linear: vec3<f32>) -> vec3<f32> {
    let c = clamp(linear, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe = max(c, vec3<f32>(0.000001));
    return select(vec3<f32>(0.0), pow(safe, vec3<f32>(1.0 / 2.2)), c > vec3<f32>(0.0));
}

fn srgb_to_linear_approx(srgb: vec3<f32>) -> vec3<f32> {
    let c = clamp(srgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe = max(c, vec3<f32>(0.000001));
    return select(vec3<f32>(0.0), pow(safe, vec3<f32>(2.2)), c > vec3<f32>(0.0));
}

fn sample_rgba_cas_srgb(
    tex: texture_2d<f32>,
    uv: vec2<f32>,
    xform: vec4<f32>,
    strength: f32,
    texel: vec2<f32>,
) -> vec3<f32> {
    let mapped = uv * xform.xy + xform.zw;
    let in_bounds = mapped.x >= 0.0 && mapped.x <= 1.0 && mapped.y >= 0.0 && mapped.y <= 1.0;
    let clamped = clamp(mapped, vec2<f32>(0.0), vec2<f32>(1.0));
    let c = linear_to_srgb_approx(textureSampleLevel(tex, tex_sampler, clamped, 0.0).rgb);
    let s = clamp(strength, 0.0, 1.0);
    if s <= 0.001 {
        return select(vec3<f32>(0.0), c, in_bounds);
    }
    let dx = vec2<f32>(texel.x, 0.0);
    let dy = vec2<f32>(0.0, texel.y);
    let n = linear_to_srgb_approx(textureSampleLevel(tex, tex_sampler, clamp(clamped - dy, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb);
    let s_px = linear_to_srgb_approx(textureSampleLevel(tex, tex_sampler, clamp(clamped + dy, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb);
    let e = linear_to_srgb_approx(textureSampleLevel(tex, tex_sampler, clamp(clamped + dx, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb);
    let w = linear_to_srgb_approx(textureSampleLevel(tex, tex_sampler, clamp(clamped - dx, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb);
    let min_c = min(c, min(min(n, s_px), min(e, w)));
    let max_c = max(c, max(max(n, s_px), max(e, w)));
    let amp = sqrt(clamp(min(min_c, vec3<f32>(1.0) - max_c) / max(max_c, vec3<f32>(0.0001)), vec3<f32>(0.0), vec3<f32>(1.0)));
    let weight = -0.22 * s * amp;
    let sharp = (c + (n + s_px + e + w) * weight) / max(vec3<f32>(1.0) + 4.0 * weight, vec3<f32>(0.0001));
    let margin = vec3<f32>(0.06 * s);
    let out_srgb = clamp(sharp, max(vec3<f32>(0.0), min_c - margin), min(vec3<f32>(1.0), max_c + margin));
    return select(vec3<f32>(0.0), out_srgb, in_bounds);
}

fn sample_nv12_srgb(
    uv: vec2<f32>,
    xform: vec4<f32>,
    strength: f32,
    texel: vec2<f32>,
) -> vec3<f32> {
    let mapped = uv * xform.xy + xform.zw;
    let in_bounds = mapped.x >= 0.0 && mapped.x <= 1.0 && mapped.y >= 0.0 && mapped.y <= 1.0;
    let clamped = clamp(mapped, vec2<f32>(0.0), vec2<f32>(1.0));

    var y_raw = textureSampleLevel(tex_a, tex_sampler, clamped, 0.0).r;
    let s = clamp(strength, 0.0, 1.0);
    if s > 0.001 {
        let dx = vec2<f32>(texel.x, 0.0);
        let dy = vec2<f32>(0.0, texel.y);
        let n = textureSampleLevel(tex_a, tex_sampler, clamp(clamped - dy, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
        let s_px = textureSampleLevel(tex_a, tex_sampler, clamp(clamped + dy, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
        let e = textureSampleLevel(tex_a, tex_sampler, clamp(clamped + dx, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
        let w = textureSampleLevel(tex_a, tex_sampler, clamp(clamped - dx, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
        let min_y = min(y_raw, min(min(n, s_px), min(e, w)));
        let max_y = max(y_raw, max(max(n, s_px), max(e, w)));
        let amp = sqrt(clamp(min(min_y, 1.0 - max_y) / max(max_y, 0.0001), 0.0, 1.0));
        let weight = -0.22 * s * amp;
        let sharp_y = (y_raw + (n + s_px + e + w) * weight) / max(1.0 + 4.0 * weight, 0.0001);
        let margin = 0.06 * s;
        y_raw = clamp(sharp_y, max(0.0, min_y - margin), min(1.0, max_y + margin));
    }

    // NV12 -> sRGB respecting bt601 (bit 0) and full_range (bit 1) flags packed in sharpen_params.w.
    let yuv_flags = u32(round(clamp(uniforms.sharpen_params.w, 0.0, 3.0)));
    let is_bt601 = (yuv_flags & 1u) != 0u;
    let is_full_range = (yuv_flags & 2u) != 0u;
    let y = select((y_raw - 16.0 / 255.0) * (255.0 / 219.0), y_raw, is_full_range);
    let uv_plane = textureSampleLevel(tex_b, tex_sampler, clamped, 0.0).rg;
    let u = select(
        (uv_plane.x - 128.0 / 255.0) * (255.0 / 224.0),
        uv_plane.x - 128.0 / 255.0,
        is_full_range,
    );
    let v = select(
        (uv_plane.y - 128.0 / 255.0) * (255.0 / 224.0),
        uv_plane.y - 128.0 / 255.0,
        is_full_range,
    );
    let r = select(y + 1.5748 * v, y + 1.402 * v, is_bt601);
    let g = select(y - 0.1873 * u - 0.4681 * v, y - 0.344136 * u - 0.714136 * v, is_bt601);
    let b = select(y + 1.8556 * u, y + 1.772 * u, is_bt601);
    let srgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    return select(vec3<f32>(0.0), srgb, in_bounds);
}

fn sample_soft_blur_rgba_srgb(
    tex: texture_2d<f32>,
    uv: vec2<f32>,
    xform: vec4<f32>,
    radius: f32,
    strength: f32,
    texel: vec2<f32>,
) -> vec3<f32> {
    if radius <= 0.0001 {
        return sample_rgba_cas_srgb(tex, uv, xform, strength, texel);
    }
    let dx = vec2<f32>(radius, 0.0);
    let dy = vec2<f32>(0.0, radius);
    var acc = linear_to_srgb_approx(sample_with_transform(tex, uv, xform)) * 0.4;
    acc += linear_to_srgb_approx(sample_with_transform(tex, uv + dx, xform)) * 0.15;
    acc += linear_to_srgb_approx(sample_with_transform(tex, uv - dx, xform)) * 0.15;
    acc += linear_to_srgb_approx(sample_with_transform(tex, uv + dy, xform)) * 0.15;
    acc += linear_to_srgb_approx(sample_with_transform(tex, uv - dy, xform)) * 0.15;
    return acc;
}

fn sample_soft_blur_nv12_srgb(
    uv: vec2<f32>,
    xform: vec4<f32>,
    radius: f32,
    strength: f32,
    texel: vec2<f32>,
) -> vec3<f32> {
    if radius <= 0.0001 {
        return sample_nv12_srgb(uv, xform, strength, texel);
    }
    let dx = vec2<f32>(radius, 0.0);
    let dy = vec2<f32>(0.0, radius);
    var acc = sample_nv12_srgb(uv, xform, 0.0, texel) * 0.4;
    acc += sample_nv12_srgb(uv + dx, xform, 0.0, texel) * 0.15;
    acc += sample_nv12_srgb(uv - dx, xform, 0.0, texel) * 0.15;
    acc += sample_nv12_srgb(uv + dy, xform, 0.0, texel) * 0.15;
    acc += sample_nv12_srgb(uv - dy, xform, 0.0, texel) * 0.15;
    return acc;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let brightness = uniforms.color_params.x;
    let contrast = uniforms.color_params.y;
    let saturation = uniforms.color_params.z;
    let dim = uniforms.color_params.w;

    let crossfade = clamp(uniforms.fx_params.x, 0.0, 1.0);
    let blur_radius = clamp(uniforms.fx_params.y, 0.0, 1.0) * 0.008;
    let is_nv12 = uniforms.fx_params.w > 0.5;
    let sharpness = clamp(uniforms.sharpen_params.x, 0.0, 1.0);
    let texel = uniforms.sharpen_params.yz;

    var srgb: vec3<f32>;
    if is_nv12 {
        srgb = sample_soft_blur_nv12_srgb(in.uv, uniforms.uv_a, blur_radius, sharpness, texel);
    } else {
        let col_a = sample_soft_blur_rgba_srgb(tex_a, in.uv, uniforms.uv_a, blur_radius, sharpness, texel);
        let col_b = sample_soft_blur_rgba_srgb(tex_b, in.uv, uniforms.uv_b, blur_radius, sharpness, texel);
        srgb = mix(col_a, col_b, crossfade);
    }

    // Apply brightness, contrast around perceptual mid-gray (0.5 sRGB), and Rec.709 saturation.
    srgb += vec3<f32>(brightness);
    srgb = (srgb - vec3<f32>(0.5)) * contrast + vec3<f32>(0.5);
    let luma = dot(srgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    srgb = mix(vec3<f32>(luma), srgb, saturation);
    srgb *= clamp(1.0 - dim, 0.0, 1.0);

    // Swapchain is sRGB, so encode graded sRGB back to linear before fragment output.
    return vec4<f32>(srgb_to_linear_approx(srgb), 1.0);
}
