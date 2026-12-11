// Draws a textured quad, transformed by the CPU-side fit math.
//
// Uniform layout must match `FitTransform::to_uniform` (four vec2 = 32 bytes).

struct Transform {
    uv_scale: vec2<f32>,
    uv_offset: vec2<f32>,
    ndc_scale: vec2<f32>,
    ndc_offset: vec2<f32>,
};

@group(0) @binding(0) var<uniform> transform: Transform;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var source_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let corner = corners[index];

    var out: VertexOut;
    let ndc = (corner * 2.0 - 1.0) * transform.ndc_scale + transform.ndc_offset;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    // Texture origin is top-left, clip-space origin is bottom-left.
    let uv = vec2<f32>(corner.x, 1.0 - corner.y);
    out.uv = uv * transform.uv_scale + transform.uv_offset;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return textureSample(source, source_sampler, in.uv);
}
