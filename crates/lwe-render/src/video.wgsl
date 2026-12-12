// Draws an NV12 video frame, converting YUV to RGB on the GPU.
//
// The two planes are separate textures (R8 luma, Rg8 interleaved chroma), so no
// per-frame RGBA conversion happens on the CPU.
//
// Uniform layout must match `YuvWallpaper::params` (24 floats = 96 bytes):
//   [0..8]   uv_scale, uv_offset, ndc_scale, ndc_offset
//   [8..12]  y_offset, y_scale, u_offset, v_offset
//   [12..16] row_r = (y, u, v)
//   [16..20] row_g
//   [20..24] row_b

struct Params {
    uv_scale: vec2<f32>,
    uv_offset: vec2<f32>,
    ndc_scale: vec2<f32>,
    ndc_offset: vec2<f32>,
    yuv: vec4<f32>,
    row_r: vec4<f32>,
    row_g: vec4<f32>,
    row_b: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var luma_plane: texture_2d<f32>;
@group(0) @binding(2) var chroma_plane: texture_2d<f32>;
@group(0) @binding(3) var plane_sampler: sampler;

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
    let ndc = (corner * 2.0 - 1.0) * params.ndc_scale + params.ndc_offset;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = vec2<f32>(corner.x, 1.0 - corner.y) * params.uv_scale + params.uv_offset;
    return out;
}

// The YUV matrix produces non-linear (gamma-encoded) RGB, but the surface is
// sRGB, so convert back to linear before writing or the image looks washed out.
fn srgb_to_linear(color: vec3<f32>) -> vec3<f32> {
    let low = color / 12.92;
    let high = pow((color + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, color <= vec3<f32>(0.04045));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let y = textureSample(luma_plane, plane_sampler, in.uv).r;
    let chroma = textureSample(chroma_plane, plane_sampler, in.uv);

    let luma = (y - params.yuv.x) * params.yuv.y;
    let u = chroma.x - params.yuv.z;
    let v = chroma.y - params.yuv.w;
    let sample = vec3<f32>(luma, u, v);

    let rgb = vec3<f32>(
        dot(sample, params.row_r.xyz),
        dot(sample, params.row_g.xyz),
        dot(sample, params.row_b.xyz),
    );
    let gamma = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(clamp(srgb_to_linear(gamma), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
