//! GPU rendering core for LWEngine.
//!
//! The renderer is surface-agnostic: callers hand it a native window handle
//! (via `lwe-core`) or an offscreen texture view plus the frame size. Platform
//! backends own native windows; this crate never imports OS windowing types.

mod fit;
mod gpu;
mod gradient;
mod offscreen;
mod renderer;
mod shader;
mod shared;
mod timer;
mod video;

pub use fit::{FitTransform, fit_transform};
pub use gpu::Gpu;
pub use gradient::Gradient;
pub use offscreen::Offscreen;
pub use renderer::Renderer;
pub use shader::{
    BUILTIN_PLASMA, ImageWallpaper, MultiPassShader, ShaderTextureInput, ShaderWallpaper,
    builtin_shader, validate_wgsl,
};
pub use video::{Nv12Planes, YuvWallpaper};

/// Errors from GPU initialization or rendering.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("no suitable GPU adapter: {0}")]
    NoAdapter(String),
    #[error("failed to request GPU device: {0}")]
    Device(String),
    #[error("surface error: {0}")]
    Surface(String),
    #[error("no render target for surface handle {0}")]
    UnknownTarget(u64),
    #[error("invalid shader:\n{message}")]
    Shader { message: String },
    #[error("failed to upload texture: {0}")]
    Upload(String),
}

/// Pick an sRGB surface format when the surface offers one.
pub fn preferred_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
}
