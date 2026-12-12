//! Static image decoding.
//!
//! Images are decoded to tightly packed RGBA8 so the renderer can upload them
//! without caring about the source format or stride. Decoding happens off the
//! render thread (INV-5); the caller decides where.

use std::path::Path;
use std::time::Duration;

use crate::{Frame, FrameSource, MediaError, SourceInfo};

/// Formats compiled into this build. AVIF is not supported yet: the pure-Rust
/// decoder is not mature enough to ship, and a C toolchain is out of scope for
/// the default build.
pub const SUPPORTED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

/// Decode an image file into an RGBA8 frame at its native size.
pub fn load_image(path: &Path) -> Result<Frame, MediaError> {
    load_image_capped(path, 0)
}

/// Decode an image, downscaling so its height never exceeds `max_height`
/// (FR-2.9). `0` keeps the native size; content is never upscaled.
pub fn load_image_capped(path: &Path, max_height: u32) -> Result<Frame, MediaError> {
    let reader = ::image::ImageReader::open(path)
        .map_err(|error| MediaError::Decode(format!("opening {}: {error}", path.display())))?
        .with_guessed_format()
        .map_err(|error| MediaError::Decode(format!("sniffing {}: {error}", path.display())))?;
    let decoded = reader
        .decode()
        .map_err(|error| MediaError::Decode(format!("decoding {}: {error}", path.display())))?;
    let mut rgba = decoded.to_rgba8();
    let (mut width, mut height) = rgba.dimensions();
    if max_height > 0 && height > max_height {
        let scale = f64::from(max_height) / f64::from(height);
        width = ((f64::from(width) * scale).round() as u32).max(1);
        height = max_height.max(1);
        rgba = ::image::imageops::resize(
            &rgba,
            width,
            height,
            ::image::imageops::FilterType::Lanczos3,
        );
    }
    Frame::new(width, height, rgba.into_raw(), Duration::ZERO)
}

/// A wallpaper source that yields the same image once.
#[derive(Debug)]
pub struct ImageSource {
    frame: Option<Frame>,
    path: String,
}

impl ImageSource {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        let frame = load_image(path)?;
        Ok(Self {
            frame: Some(frame),
            path: path.display().to_string(),
        })
    }

    /// File this source was opened from, for diagnostics.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl FrameSource for ImageSource {
    fn describe(&self) -> SourceInfo {
        SourceInfo {
            kind: "image",
            size: self.frame.as_ref().map(|frame| (frame.width, frame.height)),
            fps: None,
            duration: None,
        }
    }

    fn next_frame(&mut self) -> Result<Option<Frame>, MediaError> {
        Ok(self.frame.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_png(name: &str, width: u32, height: u32) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "lwe-media-{}-{}-{name}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let image = ::image::RgbaImage::from_fn(width, height, |x, y| {
            ::image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
        });
        image.save(&path).expect("must write test png");
        path
    }

    #[test]
    fn loads_png_as_rgba8() {
        let path = temp_png("load", 3, 2);
        let frame = load_image(&path).expect("must decode");
        assert_eq!((frame.width, frame.height), (3, 2));
        assert_eq!(frame.rgba.len(), 3 * 2 * 4);
        assert_eq!(&frame.rgba[..4], &[0, 0, 128, 255]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn image_source_yields_one_frame() {
        let path = temp_png("source", 1, 1);
        let mut source = ImageSource::open(&path).expect("must open");
        assert_eq!(source.describe().kind, "image");
        assert!(source.next_frame().expect("must decode").is_some());
        assert!(source.next_frame().expect("must end").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn caps_height_of_large_images() {
        let path = temp_png("capped", 40, 30);
        let frame = load_image_capped(&path, 10).expect("must decode");
        assert_eq!(frame.height, 10);
        assert!(frame.width <= 14, "unexpected width {}", frame.width);
        assert_eq!(
            frame.rgba.len(),
            frame.width as usize * frame.height as usize * 4
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn never_upscales_small_images() {
        let path = temp_png("small", 4, 3);
        let frame = load_image_capped(&path, 1080).expect("must decode");
        assert_eq!((frame.width, frame.height), (4, 3));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_file_is_a_decode_error() {
        let error = load_image(Path::new("definitely-missing-lwe.png")).expect_err("must fail");
        assert!(matches!(error, MediaError::Decode(_)));
    }
}
