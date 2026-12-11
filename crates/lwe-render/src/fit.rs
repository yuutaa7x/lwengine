//! Wallpaper fit math, shared by every content source.

use lwe_core::config::Fit;

/// Scale factors `(x, y)` that map a `source` rectangle onto a `target` one.
///
/// Returns `(1.0, 1.0)` for degenerate inputs to keep callers panic-free.
pub fn fit_scale(fit: Fit, source: (u32, u32), target: (u32, u32)) -> (f32, f32) {
    if source.0 == 0 || source.1 == 0 || target.0 == 0 || target.1 == 0 {
        return (1.0, 1.0);
    }
    let scale_x = target.0 as f32 / source.0 as f32;
    let scale_y = target.1 as f32 / source.1 as f32;
    match fit {
        Fit::Cover => {
            let scale = scale_x.max(scale_y);
            (scale, scale)
        }
        Fit::Contain => {
            let scale = scale_x.min(scale_y);
            (scale, scale)
        }
        Fit::Stretch => (scale_x, scale_y),
        Fit::Center => (1.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: (u32, u32) = (1920, 1080);
    const TARGET: (u32, u32) = (2560, 1080);

    #[test]
    fn cover_fills_and_crops() {
        let (x, y) = fit_scale(Fit::Cover, SOURCE, TARGET);
        assert!((x - 2560.0 / 1920.0).abs() < f32::EPSILON);
        assert_eq!(x, y);
        assert!(x * SOURCE.0 as f32 >= TARGET.0 as f32);
        assert!(y * SOURCE.1 as f32 >= TARGET.1 as f32);
    }

    #[test]
    fn contain_fits_inside() {
        let (x, y) = fit_scale(Fit::Contain, SOURCE, TARGET);
        assert_eq!(x, y);
        assert!(x * SOURCE.0 as f32 <= TARGET.0 as f32);
        assert!(y * SOURCE.1 as f32 <= TARGET.1 as f32);
    }

    #[test]
    fn stretch_uses_both_axes() {
        let (x, y) = fit_scale(Fit::Stretch, SOURCE, TARGET);
        assert!(x > y);
    }

    #[test]
    fn center_keeps_native_size() {
        assert_eq!(fit_scale(Fit::Center, SOURCE, TARGET), (1.0, 1.0));
    }

    #[test]
    fn degenerate_inputs_do_not_panic() {
        assert_eq!(fit_scale(Fit::Cover, (0, 0), TARGET), (1.0, 1.0));
        assert_eq!(fit_scale(Fit::Contain, SOURCE, (0, 0)), (1.0, 1.0));
    }
}
