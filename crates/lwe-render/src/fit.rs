//! How a wallpaper is mapped onto a monitor.
//!
//! The transform is expressed twice: `ndc_*` positions the quad in clip space,
//! `uv_*` selects the part of the source texture to sample. Doing the math on
//! the CPU keeps the shader tiny and makes every fit mode testable.

use lwe_core::config::Fit;

/// Scale/offset applied by the image shader.
///
/// Layout matches `image.wgsl`: four `vec2<f32>` (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitTransform {
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
    pub ndc_scale: [f32; 2],
    pub ndc_offset: [f32; 2],
}

impl FitTransform {
    pub const IDENTITY: Self = Self {
        uv_scale: [1.0, 1.0],
        uv_offset: [0.0, 0.0],
        ndc_scale: [1.0, 1.0],
        ndc_offset: [0.0, 0.0],
    };

    /// Packed uniform data in the order the shader expects.
    pub fn to_uniform(self) -> [f32; 8] {
        [
            self.uv_scale[0],
            self.uv_scale[1],
            self.uv_offset[0],
            self.uv_offset[1],
            self.ndc_scale[0],
            self.ndc_scale[1],
            self.ndc_offset[0],
            self.ndc_offset[1],
        ]
    }
}

/// Compute the transform for `fit`.
///
/// Zero-sized inputs fall back to the identity so a transient resize cannot
/// produce NaNs.
pub fn fit_transform(fit: Fit, source: (u32, u32), target: (u32, u32)) -> FitTransform {
    if source.0 == 0 || source.1 == 0 || target.0 == 0 || target.1 == 0 {
        return FitTransform::IDENTITY;
    }
    let source_aspect = source.0 as f32 / source.1 as f32;
    let target_aspect = target.0 as f32 / target.1 as f32;
    let mut transform = FitTransform::IDENTITY;

    match fit {
        Fit::Cover => {
            if source_aspect > target_aspect {
                // Source is wider: crop the left/right edges.
                let scale = target_aspect / source_aspect;
                transform.uv_scale = [scale, 1.0];
                transform.uv_offset = [(1.0 - scale) / 2.0, 0.0];
            } else {
                // Source is taller: crop top/bottom.
                let scale = source_aspect / target_aspect;
                transform.uv_scale = [1.0, scale];
                transform.uv_offset = [0.0, (1.0 - scale) / 2.0];
            }
        }
        Fit::Contain => {
            if source_aspect > target_aspect {
                // Image is wider: letterbox above and below.
                transform.ndc_scale = [1.0, target_aspect / source_aspect];
            } else {
                transform.ndc_scale = [source_aspect / target_aspect, 1.0];
            }
        }
        Fit::Stretch => {}
        Fit::Center => {
            transform.ndc_scale = [
                source.0 as f32 / target.0 as f32,
                source.1 as f32 / target.1 as f32,
            ];
        }
    }

    transform
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretch_is_identity() {
        let transform = fit_transform(Fit::Stretch, (100, 100), (1920, 1080));
        assert_eq!(transform, FitTransform::IDENTITY);
    }

    #[test]
    fn cover_crops_the_wider_source() {
        // 16:9 image on a 4:3 screen: scale down the horizontal UV range.
        let transform = fit_transform(Fit::Cover, (1920, 1080), (1024, 768));
        assert!(transform.uv_scale[0] < 1.0);
        assert_eq!(transform.uv_scale[1], 1.0);
        assert_eq!(transform.ndc_scale, [1.0, 1.0]);
        let start = transform.uv_offset[0];
        assert!(start > 0.0);
        assert!((start * 2.0 + transform.uv_scale[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn contain_letterboxes_without_cropping() {
        let transform = fit_transform(Fit::Contain, (1920, 1080), (1024, 768));
        assert_eq!(transform.uv_scale, [1.0, 1.0]);
        assert!(transform.ndc_scale[1] < 1.0);
        assert_eq!(transform.ndc_scale[0], 1.0);
    }

    #[test]
    fn contain_with_tall_source_letterboxes_on_the_sides() {
        let transform = fit_transform(Fit::Contain, (1080, 1920), (1920, 1080));
        assert!(transform.ndc_scale[0] < 1.0);
        assert_eq!(transform.ndc_scale[1], 1.0);
    }

    #[test]
    fn center_uses_the_pixel_ratio() {
        let transform = fit_transform(Fit::Center, (960, 540), (1920, 1080));
        assert_eq!(transform.ndc_scale, [0.5, 0.5]);
        assert_eq!(transform.ndc_offset, [0.0, 0.0]);
    }

    #[test]
    fn zero_sizes_are_safe() {
        assert_eq!(
            fit_transform(Fit::Cover, (0, 0), (1920, 1080)),
            FitTransform::IDENTITY
        );
    }

    #[test]
    fn uniform_packing_order_is_stable() {
        let transform = FitTransform {
            uv_scale: [1.0, 2.0],
            uv_offset: [3.0, 4.0],
            ndc_scale: [5.0, 6.0],
            ndc_offset: [7.0, 8.0],
        };
        assert_eq!(
            transform.to_uniform(),
            [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]
        );
        assert_eq!(std::mem::size_of::<[f32; 8]>(), 32);
    }
}
