// Blends the outgoing and incoming wallpaper layers during a crossfade (FR-1.6).
//
// Both layers are render targets in the surface format (sRGB), so sampling
// decodes to linear and the sRGB target encodes the result again: the blend is
// done in linear light.
//
// Uniform layout: one vec4; `.x` is the blend factor (0 = old, 1 = new).
// A vec4 keeps the struct size at 16 bytes, matching the uniform buffer.

struct FadeParams {
    factor: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: FadeParams;
@group(0) @binding(1) var old_layer: texture_2d<f32>;
@group(0) @binding(2) var new_layer: texture_2d<f32>;
@group(0) @binding(3) var layer_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    // One large triangle covering the clip-space square.
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 2.0),
    );
    let corner = corners[index];
    var out: VertexOut;
    out.position = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let old_color = textureSample(old_layer, layer_sampler, in.uv);
    let new_color = textureSample(new_layer, layer_sampler, in.uv);
    return mix(old_color, new_color, params.factor.x);
}
