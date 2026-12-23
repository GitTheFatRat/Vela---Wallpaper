struct Uniforms {
    resolution: vec2<f32>,
    time: f32,
    _pad: f32,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let pos = positions[vertex_index];
    return vec4<f32>(pos, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) frag_coord: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(uniforms.resolution, vec2<f32>(1.0, 1.0));
    let uv = frag_coord.xy / res;
    let t = uniforms.time * 0.28;

    let wave_a = 0.5 + 0.5 * sin(uv.x * 2.4 + t + uv.y * 1.3);
    let wave_b = 0.5 + 0.5 * cos(uv.y * 2.8 - t * 0.7 + uv.x * 0.9);

    let base_dark = vec3<f32>(0.055, 0.075, 0.115);
    let slate_blue = vec3<f32>(0.110, 0.175, 0.280);
    let muted_teal = vec3<f32>(0.095, 0.195, 0.240);

    var color = mix(base_dark, slate_blue, wave_a * 0.65);
    color = mix(color, muted_teal, wave_b * 0.35);

    let centered = uv - vec2<f32>(0.5, 0.5);
    let vignette = 1.0 - smoothstep(0.35, 0.95, length(centered));
    color *= mix(0.76, 1.05, vignette);

    return vec4<f32>(color, 1.0);
}
