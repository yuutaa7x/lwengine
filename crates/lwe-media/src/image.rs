//! Static image decoding.
//!
//! Images are decoded to tightly packed RGBA8 so the renderer can upload them
//! without caring about the source format or stride. Decoding happens off the
//! render thread (INV-5); the caller decides where.
//!
//! PNG, JPEG, and WebP decode in-process through the `image` crate. AVIF goes
//! through a local `ffmpeg` process by default, or in-process through
//! `ffmpeg-next` when the `video-ffmpeg` feature is enabled: the `image` crate
//! only ships a pure-Rust AVIF *encoder*, and its decoder links a system
//! `libdav1d` (ADR-0006). Everything here still returns the same [`Frame`].

use std::path::Path;
use std::time::Duration;

#[cfg(not(feature = "video-ffmpeg"))]
use std::process::{Command, Stdio};

#[cfg(not(feature = "video-ffmpeg"))]
use serde_json::Value;

use crate::{Frame, FrameSource, MediaError, SourceInfo};

/// Formats [`load_image`] can load. AVIF needs `ffmpeg` on `PATH` by default;
/// with the `video-ffmpeg` feature all formats, including AVIF, decode
/// in-process.
pub const SUPPORTED_EXTENSIONS: &[&str] = &["avif", "png", "jpg", "jpeg", "webp"];

/// Extension routed to the `ffmpeg` decoder rather than the `image` crate.
const AVIF_EXTENSION: &str = "avif";

/// Decode an image file into an RGBA8 frame at its native size.
pub fn load_image(path: &Path) -> Result<Frame, MediaError> {
    load_image_capped(path, 0)
}

/// Write an RGBA8 buffer as a PNG file.
///
/// Used for still wallpapers that are handed to the OS desktop instead of the
/// GPU: Windows and most desktop shells accept a PNG path directly.
///
/// The file is a hand-off to the compositor, not an archive: it is read once,
/// right away, and rewritten on the next apply. It is therefore encoded with
/// the fast compressor and a cheap row filter; spending 200 ms on a smaller
/// file would be paid by every start (NFR-5).
pub fn save_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), MediaError> {
    use ::image::ImageEncoder as _;
    use ::image::codecs::png::{CompressionType, FilterType, PngEncoder};

    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if expected != Some(rgba.len()) {
        return Err(MediaError::Decode(format!(
            "buffer does not match {width}x{height}"
        )));
    }
    let file = std::fs::File::create(path)
        .map_err(|error| MediaError::Decode(format!("creating {}: {error}", path.display())))?;
    PngEncoder::new_with_quality(
        std::io::BufWriter::new(file),
        CompressionType::Fast,
        FilterType::Sub,
    )
    .write_image(rgba, width, height, ::image::ExtendedColorType::Rgba8)
    .map_err(|error| MediaError::Decode(format!("writing {}: {error}", path.display())))
}

/// Decode an image, downscaling so its height never exceeds `max_height`
/// (FR-2.9). `0` keeps the native size; content is never upscaled.
pub fn load_image_capped(path: &Path, max_height: u32) -> Result<Frame, MediaError> {
    let (width, height, rgba) = if has_extension(path, AVIF_EXTENSION) {
        decode_avif(path)?
    } else {
        let reader = ::image::ImageReader::open(path)
            .map_err(|error| MediaError::Decode(format!("opening {}: {error}", path.display())))?
            .with_guessed_format()
            .map_err(|error| MediaError::Decode(format!("sniffing {}: {error}", path.display())))?;
        let decoded = reader
            .decode()
            .map_err(|error| MediaError::Decode(format!("decoding {}: {error}", path.display())))?;
        let rgba = decoded.to_rgba8();
        let (width, height) = rgba.dimensions();
        (width, height, rgba.into_raw())
    };

    // Validates the buffer once, before any resize allocates a second one.
    let frame = Frame::new(width, height, rgba, Duration::ZERO)?;
    if max_height == 0 || frame.height <= max_height {
        return Ok(frame);
    }
    let scale = f64::from(max_height) / f64::from(frame.height);
    let scaled_width = ((f64::from(frame.width) * scale).round() as u32).max(1);
    let scaled_height = max_height.max(1);
    let buffer = ::image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .ok_or_else(|| MediaError::Decode("decoded buffer does not match its size".to_owned()))?;
    let resized = ::image::imageops::resize(
        &buffer,
        scaled_width,
        scaled_height,
        ::image::imageops::FilterType::Lanczos3,
    );
    Frame::new(
        scaled_width,
        scaled_height,
        resized.into_raw(),
        Duration::ZERO,
    )
}

/// Case-insensitive extension test, so `IMG.AVIF` is still AVIF.
fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

/// Program used to decode. Overridable for tests and unusual installs.
#[cfg(not(feature = "video-ffmpeg"))]
fn decode_program() -> String {
    std::env::var("LWE_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned())
}

#[cfg(not(feature = "video-ffmpeg"))]
fn probe_program() -> String {
    std::env::var("LWE_FFPROBE").unwrap_or_else(|_| "ffprobe".to_owned())
}

/// What `ffprobe` reports about an AVIF file.
#[cfg(not(feature = "video-ffmpeg"))]
struct AvifInfo {
    width: u32,
    height: u32,
    /// AVIF keeps alpha in a second video stream; without merging it the result
    /// is fully opaque.
    alpha: bool,
}

/// Read the geometry (and alpha presence) of an AVIF file.
#[cfg(not(feature = "video-ffmpeg"))]
fn probe_avif(path: &Path) -> Result<AvifInfo, MediaError> {
    let output = Command::new(probe_program())
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=width,height:stream_tags=title",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            MediaError::Tool(format!(
                "running `{}` for {} (install FFmpeg and put it on PATH, or set LWE_FFPROBE): {error}",
                probe_program(),
                path.display()
            ))
        })?;
    if !output.status.success() {
        return Err(MediaError::Decode(format!(
            "ffprobe failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let json: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        MediaError::Decode(format!(
            "parsing ffprobe output for {}: {error}",
            path.display()
        ))
    })?;
    let streams = json
        .get("streams")
        .and_then(Value::as_array)
        .filter(|streams| !streams.is_empty())
        .ok_or_else(|| MediaError::Decode(format!("no image stream in {}", path.display())))?;

    let primary = &streams[0];
    let width = primary
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            MediaError::Decode(format!("ffprobe reported no width for {}", path.display()))
        })?;
    let height = primary
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            MediaError::Decode(format!("ffprobe reported no height for {}", path.display()))
        })?;

    let alpha = streams.len() > 1
        || streams.iter().any(|stream| {
            stream
                .pointer("/tags/title")
                .and_then(Value::as_str)
                .is_some_and(|title| title.eq_ignore_ascii_case("alpha"))
        });

    Ok(AvifInfo {
        width,
        height,
        alpha,
    })
}

/// Decode a still AVIF into RGBA8 through `ffmpeg`.
///
/// The colour and alpha planes arrive as separate streams, so alpha files need
/// `alphamerge`; otherwise ffmpeg happily returns opaque pixels.
#[cfg(not(feature = "video-ffmpeg"))]
fn decode_avif(path: &Path) -> Result<(u32, u32, Vec<u8>), MediaError> {
    let info = probe_avif(path)?;
    let mut command = Command::new(decode_program());
    command.args(["-v", "error", "-nostdin", "-i"]).arg(path);
    if info.alpha {
        command.args([
            "-filter_complex",
            "[0:v:0][0:v:1]alphamerge=shortest=1,format=rgba",
        ]);
    }
    let output = command
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            MediaError::Tool(format!(
                "running `{}` for {} (install FFmpeg and put it on PATH, or set LWE_FFMPEG): {error}",
                decode_program(),
                path.display()
            ))
        })?;
    if !output.status.success() {
        return Err(MediaError::Decode(format!(
            "ffmpeg failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let expected = usize::try_from(info.width)
        .ok()
        .and_then(|width| {
            usize::try_from(info.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4));
    if expected != Some(output.stdout.len()) {
        return Err(MediaError::Decode(format!(
            "ffmpeg returned {} bytes for {}x{} RGBA from {}, expected {}",
            output.stdout.len(),
            info.width,
            info.height,
            path.display(),
            expected.unwrap_or(0)
        )));
    }
    Ok((info.width, info.height, output.stdout))
}

#[cfg(feature = "video-ffmpeg")]
include!("image_avif_inprocess.rs");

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

    /// Fixture under `assets/test/`, generated from synthetic pixels (CC0).
    fn asset(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/test")
            .join(name)
    }

    /// AVIF needs the external decoder only without `video-ffmpeg`; skip
    /// loudly instead of passing silently.
    fn ffmpeg_available() -> bool {
        #[cfg(feature = "video-ffmpeg")]
        {
            true
        }
        #[cfg(not(feature = "video-ffmpeg"))]
        {
            use std::process::{Command, Stdio};
            let has = |program: &str| {
                Command::new(program)
                    .arg("-version")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false)
            };
            let ready = has("ffmpeg") && has("ffprobe");
            if !ready {
                eprintln!(
                    "SKIPPED: AVIF decode test needs ffmpeg and ffprobe on PATH (see ADR-0006)"
                );
            }
            ready
        }
    }

    fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
        let offset = (y as usize * frame.width as usize + x as usize) * 4;
        [
            frame.rgba[offset],
            frame.rgba[offset + 1],
            frame.rgba[offset + 2],
            frame.rgba[offset + 3],
        ]
    }

    fn assert_close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for channel in 0..3 {
            let difference = actual[channel].abs_diff(expected[channel]);
            assert!(
                difference <= tolerance,
                "channel {channel}: got {:?}, expected {:?} (±{tolerance})",
                actual,
                expected
            );
        }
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
    fn saved_png_round_trips() {
        let frame = load_image(&temp_png("roundtrip", 6, 4)).expect("must decode");
        let path = std::env::temp_dir().join(format!("lwe-media-{}-saved.png", std::process::id()));
        save_png(&path, frame.width, frame.height, &frame.rgba).expect("must save");
        let reloaded = load_image(&path).expect("must reload");
        assert_eq!((reloaded.width, reloaded.height), (6, 4));
        assert_eq!(reloaded.rgba, frame.rgba);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_file_is_a_decode_error() {
        let error = load_image(Path::new("definitely-missing-lwe.png")).expect_err("must fail");
        assert!(matches!(error, MediaError::Decode(_)));
    }

    #[test]
    fn loads_avif_without_alpha() {
        if !ffmpeg_available() {
            return;
        }
        let frame = load_image(&asset("still.avif")).expect("must decode avif");
        assert_eq!((frame.width, frame.height), (8, 6));
        assert_eq!(frame.rgba.len(), 8 * 6 * 4);
        // Quadrants; AVIF is lossy, so allow codec noise.
        assert_close(pixel(&frame, 0, 0), [220, 30, 30, 255], 16);
        assert_close(pixel(&frame, 7, 0), [30, 200, 40, 255], 16);
        assert_close(pixel(&frame, 0, 5), [40, 60, 220, 255], 16);
        assert_close(pixel(&frame, 7, 5), [240, 240, 40, 255], 16);
        assert!(
            frame.rgba.chunks_exact(4).all(|pixel| pixel[3] == 255),
            "an opaque avif must stay opaque"
        );
    }

    #[test]
    fn avif_keeps_its_alpha_channel() {
        if !ffmpeg_available() {
            return;
        }
        let frame = load_image(&asset("alpha.avif")).expect("must decode avif");
        assert_eq!((frame.width, frame.height), (4, 4));
        // Left half transparent, right half opaque.
        assert!(
            pixel(&frame, 0, 0)[3] < 8,
            "expected transparency, got {:?}",
            pixel(&frame, 0, 0)
        );
        assert!(
            pixel(&frame, 1, 0)[3] < 8,
            "expected transparency, got {:?}",
            pixel(&frame, 1, 0)
        );
        assert!(
            pixel(&frame, 3, 0)[3] > 247,
            "expected opacity, got {:?}",
            pixel(&frame, 3, 0)
        );
    }

    #[test]
    fn avif_respects_the_height_cap() {
        if !ffmpeg_available() {
            return;
        }
        let frame = load_image_capped(&asset("still.avif"), 3).expect("must decode avif");
        assert_eq!(frame.height, 3);
        assert_eq!(frame.width, 4, "8x6 capped to height 3 must be 4x3");
        assert_eq!(frame.rgba.len(), 4 * 3 * 4);
    }

    #[test]
    fn corrupt_avif_is_a_decode_error() {
        if !ffmpeg_available() {
            return;
        }
        let path =
            std::env::temp_dir().join(format!("lwe-media-{}-corrupt.avif", std::process::id()));
        std::fs::write(&path, b"this is not an avif file").expect("must write");
        let error = load_image(&path).expect_err("must fail");
        assert!(
            matches!(error, MediaError::Decode(_)),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn avif_extension_is_case_insensitive() {
        assert!(has_extension(Path::new("A.AVIF"), AVIF_EXTENSION));
        assert!(has_extension(Path::new("a.Avif"), AVIF_EXTENSION));
        assert!(!has_extension(Path::new("a.png"), AVIF_EXTENSION));
        assert!(!has_extension(Path::new("avif"), AVIF_EXTENSION));
    }
}
