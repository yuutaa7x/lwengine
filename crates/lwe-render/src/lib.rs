//! GPU rendering core for LWEngine.
//!
//! The renderer is surface-agnostic: callers hand it a `TextureView` (from a
//! window surface or an offscreen texture) plus the frame size. Platform
//! backends own native windows; this crate never imports OS windowing types.

mod fit;
mod gpu;
mod gradient;
mod offscreen;

pub use fit::fit_scale;
pub use gpu::Gpu;
pub use gradient::Gradient;
pub use offscreen::Offscreen;

/// Errors from GPU initialization or rendering.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("no suitable GPU adapter: {0}")]
    NoAdapter(String),
    #[error("failed to request GPU device: {0}")]
    Device(String),
}

/// Pick an sRGB surface format when the surface offers one.
pub fn preferred_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
}
