//! Small preview frames for the GUI library grid.
//!
//! Both stills and videos go through the same decoders the daemon uses, so the
//! GUI's thumbnails work without an external `ffmpeg` binary when the
//! `video-ffmpeg` feature is enabled. The result is a tightly packed RGBA8
//! [`Frame`] whose long edge is at most `max_edge`.

use std::path::Path;
use std::time::Duration;

use crate::{Frame, MediaError};

/// Decode one preview frame from a still image or video file.
///
/// The media kind is decided by file extension, matching the library scanner.
/// Corrupt files or unsupported extensions return a typed [`MediaError`].
pub fn load_thumbnail(path: &Path, max_edge: u32) -> Result<Frame, MediaError> {
    let max_edge = max_edge.max(1);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png" | "jpg" | "jpeg" | "webp" | "avif") => image_thumbnail(path, max_edge),
        Some("mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v") => video_thumbnail(path, max_edge),
        _ => Err(MediaError::Unsupported(format!(
            "no thumbnail decoder for {}",
            path.display()
        ))),
    }
}

fn image_thumbnail(path: &Path, max_edge: u32) -> Result<Frame, MediaError> {
    let frame = crate::image::load_image_capped(path, max_edge)?;
    downscale(frame, max_edge)
}

fn video_thumbnail(path: &Path, max_edge: u32) -> Result<Frame, MediaError> {
    use crate::video::HwAccel;

    let info = crate::video::probe(path, max_edge, HwAccel::Off)?;
    let mut decoder = open_video_decoder(path, &info)?;
    // Seek a little into longer clips so the preview is not the (often black)
    // first frame. Short clips, or containers that cannot seek, use frame one.
    let mut seeked = false;
    if info
        .duration
        .is_some_and(|duration| duration >= Duration::from_secs(2))
    {
        seeked = decoder.seek_to_seconds(1.0);
    }
    let mut frame = decoder.next_frame()?;
    if frame.is_none() && seeked {
        let mut fresh = open_video_decoder(path, &info)?;
        frame = fresh.next_frame()?;
    }
    let frame = frame.ok_or_else(|| {
        MediaError::Decode(format!(
            "decoding {} produced no video frame",
            path.display()
        ))
    })?;
    let rgba = nv12_to_rgba(&frame)?;
    let frame = Frame::new(frame.width, frame.height, rgba, Duration::ZERO)?;
    downscale(frame, max_edge)
}

fn open_video_decoder(
    path: &Path,
    info: &crate::video::VideoInfo,
) -> Result<crate::video::VideoDecoder, MediaError> {
    #[cfg(feature = "video-ffmpeg")]
    {
        crate::video::VideoDecoder::open(path, info, None)
    }
    #[cfg(not(feature = "video-ffmpeg"))]
    {
        crate::video::VideoDecoder::open(path, info)
    }
}

/// Shrink `frame` so neither edge exceeds `max_edge`, keeping the aspect ratio.
fn downscale(frame: Frame, max_edge: u32) -> Result<Frame, MediaError> {
    if frame.width <= max_edge && frame.height <= max_edge {
        return Ok(frame);
    }
    let (width, height) = (frame.width, frame.height);
    let image = ::image::RgbaImage::from_raw(width, height, frame.rgba).ok_or_else(|| {
        MediaError::Decode("decoded frame buffer does not match its size".to_owned())
    })?;
    let scale = f64::from(max_edge) / f64::from(width.max(height));
    let scaled_width = ((f64::from(width) * scale).round() as u32).max(1);
    let scaled_height = ((f64::from(height) * scale).round() as u32).max(1);
    let resized = ::image::imageops::resize(
        &image,
        scaled_width,
        scaled_height,
        ::image::imageops::FilterType::Triangle,
    );
    Frame::new(scaled_width, scaled_height, resized.into_raw(), frame.pts)
}

/// Convert a decoder's NV12 frame to RGBA8 using BT.601 limited range, which
/// is accurate enough for thumbnails and avoids a second FFmpeg scale.
fn nv12_to_rgba(frame: &crate::video::VideoFrame) -> Result<Vec<u8>, MediaError> {
    let width = usize::try_from(frame.width)
        .map_err(|_| MediaError::Decode("video frame width overflow".to_owned()))?;
    let height = usize::try_from(frame.height)
        .map_err(|_| MediaError::Decode("video frame height overflow".to_owned()))?;
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(MediaError::Decode(
            "NV12 frame must have positive even dimensions".to_owned(),
        ));
    }
    if frame.luma.len() != width * height || frame.chroma.len() != width * height / 2 {
        return Err(MediaError::Decode(
            "NV12 frame planes do not match its dimensions".to_owned(),
        ));
    }
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        let luma_row = y * width;
        let chroma_row = (y / 2) * width;
        for x in 0..width {
            let luma = i32::from(frame.luma[luma_row + x]);
            let chroma_col = (x / 2) * 2;
            let u = i32::from(frame.chroma[chroma_row + chroma_col]) - 128;
            let v = i32::from(frame.chroma[chroma_row + chroma_col + 1]) - 128;
            let c = (luma - 16).max(0);
            let r = ((298 * c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            let offset = (y * width + x) * 4;
            rgba[offset] = r;
            rgba[offset + 1] = g;
            rgba[offset + 2] = b;
            rgba[offset + 3] = 255;
        }
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/test")
            .join(name)
    }

    /// Without `video-ffmpeg`, video/AVIF thumbnails shell out to ffmpeg.
    fn external_decoder_available() -> bool {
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
                    .is_ok_and(|status| status.success())
            };
            let ready = has("ffmpeg") && has("ffprobe");
            if !ready {
                eprintln!("SKIPPED: thumbnail test needs ffmpeg on PATH (or LWE_FFMPEG)");
            }
            ready
        }
    }

    #[test]
    fn encodes_nv12_to_rgba() {
        // 2x2 black (limited-range luma 16, chroma 128) becomes opaque black.
        let frame = crate::video::VideoFrame {
            width: 2,
            height: 2,
            luma: vec![16; 4],
            chroma: vec![128; 2],
        };
        let rgba = nv12_to_rgba(&frame).expect("valid NV12");
        assert_eq!(
            rgba,
            vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn rejects_mismatched_nv12_buffer() {
        let frame = crate::video::VideoFrame {
            width: 2,
            height: 2,
            luma: vec![16; 3],
            chroma: vec![128; 2],
        };
        assert!(matches!(nv12_to_rgba(&frame), Err(MediaError::Decode(_))));
    }

    #[test]
    fn still_thumbnail_is_capped_on_its_long_edge() {
        let frame = load_thumbnail(&asset("still.png"), 64).expect("PNG must decode");
        assert!(frame.width <= 64 && frame.height <= 64);
        assert!(frame.width > 0 && frame.height > 0);
    }

    #[test]
    fn avif_thumbnail_decodes() {
        if !external_decoder_available() {
            return;
        }
        let frame = load_thumbnail(&asset("still.avif"), 64).expect("AVIF must decode");
        assert!(frame.width <= 64 && frame.height <= 64);
        assert!(frame.width > 0 && frame.height > 0);
    }

    #[test]
    fn video_thumbnail_decodes() {
        if !external_decoder_available() {
            return;
        }
        let frame = load_thumbnail(&asset("loop-tiny.mp4"), 64).expect("video must decode");
        assert!(frame.width <= 64 && frame.height <= 64);
        assert!(frame.width > 0 && frame.height > 0);
    }
}
