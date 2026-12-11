struct Params {
    time: f32,
    width: f32,
    height: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> params: Params;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    // Fullscreen triangle.
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VsOut;
    let position = positions[index];
    out.position = vec4<f32>(position, 0.0, 1.0);
    out.uv = (position + vec2<f32>(1.0, 1.0)) * 0.5;
    return out;
}

@fragment
fn fs_main(input: VsOut) -> @location(0) vec4<f32> {
    let t = params.time;
    let uv = input.uv;

    let deep = vec3<f32>(0.04, 0.07, 0.16);
    let teal = vec3<f32>(0.16, 0.55, 0.78);
    let magenta = vec3<f32>(0.82, 0.28, 0.55);

    let wave_x = 0.5 + 0.5 * sin(uv.x * 6.28318 + t * 0.7);
    let wave_y = 0.5 + 0.5 * sin(uv.y * 4.0 - t * 0.5);
    let diagonal = 0.5 + 0.5 * sin((uv.x + uv.y) * 3.0 + t * 0.3);

    var color = mix(deep, teal, wave_x * diagonal);
    color = mix(color, magenta, smoothstep(0.35, 0.85, wave_y * wave_x));

    // Subtle vignette so surface edges are visible.
    let centered = uv - vec2<f32>(0.5, 0.5);
    let vignette = 1.0 - dot(centered, centered) * 0.9;
    return vec4<f32>(color * vignette, 1.0);
}
