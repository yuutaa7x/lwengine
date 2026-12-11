// Built-in shader wallpaper (`shader:plasma`).
// Uniform layout must match `ShaderWallpaper`: four f32 = 16 bytes.

struct Globals {
    time: f32,
    width: f32,
    height: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> globals: Globals;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(positions[index], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let resolution = vec2<f32>(globals.width, globals.height);
    let uv = position.xy / max(resolution, vec2<f32>(1.0, 1.0));
    let t = globals.time;

    let v = sin(uv.x * 9.0 + t * 1.1)
        + sin(uv.y * 11.0 - t * 1.3)
        + sin((uv.x + uv.y) * 6.0 + t * 0.7);

    var color: vec3<f32>;
    color.r = 0.5 + 0.5 * sin(v + t * 0.60);
    color.g = 0.5 + 0.5 * sin(v + 2.09 + t * 0.40);
    color.b = 0.5 + 0.5 * sin(v + 4.19 + t * 0.20);

    // Darken the edges a little so desktop icons stay readable.
    let vignette = smoothstep(1.1, 0.2, distance(uv, vec2<f32>(0.5, 0.5)));
    return vec4<f32>(color * mix(0.55, 1.0, vignette), 1.0);
}
