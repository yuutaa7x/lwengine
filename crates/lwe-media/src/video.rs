#![allow(unsafe_code)]
//! Video decoding (M2).
//!
//! Frames are delivered as NV12 (luma + interleaved chroma), already scaled
//! down to `max_height` (FR-2.9), so the renderer never sees a 4K buffer on a
//! 1080p screen. Decoding runs on a worker thread (INV-5).
//!
//! Two implementations share this module's public types:
//! * without `video-ffmpeg`: a local `ffmpeg`/`ffprobe` child process
//!   (ADR-0005);
//! * with `video-ffmpeg`: in-process decode through `ffmpeg-next`.
//!
//! Both expose the same [`VideoDecoder`] and [`probe`] API.

use std::time::Duration;

use crate::MediaError;

/// One decoded video frame in NV12: a luma plane plus interleaved chroma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// `width * height` bytes.
    pub luma: Vec<u8>,
    /// `width * height / 2` bytes; each row is `width` bytes of U,V pairs.
    pub chroma: Vec<u8>,
}

impl VideoFrame {
    pub fn luma_bytes(width: u32, height: u32) -> usize {
        width as usize * height as usize
    }

    pub fn chroma_bytes(width: u32, height: u32) -> usize {
        width as usize * height as usize / 2
    }
}

/// A decoded video frame whose pixels live in a GPU texture shared with the
/// renderer via an OS shared handle (true zero-copy).
///
/// Only produced by the in-process decoder on Windows when hardware decode is
/// active. The `handle` is an OS shared handle (NT handle on Windows) that the
/// renderer opens and imports; the decoder no longer owns the pixels.
#[derive(Debug)]
pub struct SharedFrame {
    pub width: u32,
    pub height: u32,
    /// OS shared handle (NT handle on Windows), as a raw `isize` so the type
    /// stays Send/Sync across the decode thread boundary.
    pub handle: isize,
    /// Raw D3D12 resource pointer (AddRef'd) for the direct zero-copy path;
    /// `0` when the frame is shared via `handle` instead.
    pub resource_ptr: isize,
}

/// A hardware-decoded frame still in a GPU texture on the presenter's
/// device (ID3D11Texture2D* on Windows, AddRef'd). No CPU copy was made.
/// Dropped via Release on Windows; presenter clone keeps it alive for blt.
#[derive(Debug)]
pub struct TextureFrame {
    pub width: u32,
    pub height: u32,
    pub texture_ptr: isize,
    pub array_slice: u32,
}

#[cfg(all(windows, feature = "video-ffmpeg"))]
impl Drop for TextureFrame {
    fn drop(&mut self) {
        if self.texture_ptr != 0 {
            // SAFETY: texture_ptr is an AddRef'd ID3D11Texture2D*; Release is vtable index 2.
            unsafe {
                let raw = self.texture_ptr as *mut std::ffi::c_void;
                let vtable = *(raw as *mut *mut usize);
                let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                    std::mem::transmute(vtable.add(2).read());
                release(raw);
            }
        }
    }
}

/// Hardware decoder the caller allows us to try.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwAccel {
    #[default]
    Auto,
    Off,
}

/// What the probe reports about a video file.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub source: (u32, u32),
    pub fps: f64,
    pub duration: Option<Duration>,
    pub hwaccel: Option<&'static str>,
}

/// Compute the decode size for `source`, never upscaling and keeping the aspect
/// ratio.
pub fn scaled_size(source: (u32, u32), max_height: u32) -> (u32, u32) {
    let (width, height) = (source.0.max(1), source.1.max(1));
    if max_height == 0 || max_height >= height {
        return ((width & !1).max(2), (height & !1).max(2));
    }
    let scale = f64::from(max_height) / f64::from(height);
    let scaled_w = (f64::from(width) * scale).round().max(2.0) as u32;
    ((scaled_w & !1).max(2), (max_height & !1).max(2))
}

/// Parse an ffprobe rate such as `30/1` or `30000/1001`.
#[allow(dead_code)]
pub(crate) fn parse_rate(text: &str) -> Option<f64> {
    let (num, den) = text.split_once('/')?;
    let num: f64 = num.trim().parse().ok()?;
    let den: f64 = den.trim().parse().ok()?;
    if den <= 0.0 || num <= 0.0 || !num.is_finite() {
        return None;
    }
    let rate = num / den;
    (rate > 0.0 && rate < 1000.0).then_some(rate)
}

#[cfg(not(feature = "video-ffmpeg"))]
include!("video_subprocess.rs");

#[cfg(feature = "video-ffmpeg")]
include!("video_inprocess.rs");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_small_videos_untouched() {
        assert_eq!(scaled_size((1920, 1080), 0), (1920, 1080));
        assert_eq!(scaled_size((1920, 1080), 2160), (1920, 1080));
    }

    #[test]
    fn downscales_4k_to_1080p() {
        assert_eq!(scaled_size((3840, 2160), 1080), (1920, 1080));
    }

    #[test]
    fn downscales_to_even_dimensions() {
        let (width, height) = scaled_size((2560, 1440), 900);
        assert_eq!(height, 900);
        assert_eq!(width % 2, 0);
        assert!(width <= 1600);
    }

    #[test]
    fn never_returns_zero() {
        let (width, height) = scaled_size((1, 1), 0);
        assert!(width >= 2 && height >= 2);
    }

    #[test]
    fn parses_ffprobe_rates() {
        assert_eq!(parse_rate("30/1"), Some(30.0));
        assert!((parse_rate("30000/1001").expect("valid") - 29.97).abs() < 0.01);
        assert_eq!(parse_rate("0/0"), None);
        assert_eq!(parse_rate("garbage"), None);
    }

    /// Generate a tiny synthetic clip with `ffmpeg`; returns `None` when the
    /// ffmpeg build on PATH lacks the encoder (the caller skips loudly).
    fn generate_clip(name: &str, encoder_args: &[&str]) -> Option<std::path::PathBuf> {
        let path = std::env::temp_dir().join(format!(
            "lwe-media-{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos()
        ));
        let mut command = std::process::Command::new(
            std::env::var("LWE_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned()),
        );
        command
            .args([
                "-y",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48:rate=10:duration=0.3",
            ])
            .args(encoder_args)
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match command.status() {
            Ok(status) if status.success() => Some(path),
            _ => None,
        }
    }

    fn assert_clip_decodes(path: &std::path::Path) {
        let info = probe(path, 0, HwAccel::Off).expect("probe must succeed");
        assert_eq!(info.source, (64, 48));
        assert!(info.fps > 0.0);
        #[cfg(not(feature = "video-ffmpeg"))]
        let decoder = VideoDecoder::open(path, &info);
        #[cfg(feature = "video-ffmpeg")]
        let decoder = VideoDecoder::open(path, &info, None);
        let mut decoder = decoder.expect("decoder must open");
        let frame = decoder
            .next_frame()
            .expect("decode must succeed")
            .expect("clip must yield a frame");
        assert!(frame.width >= 2 && frame.height >= 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn decodes_hevc_in_mp4_when_ffmpeg_has_libx265() {
        let args = [
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error",
        ];
        match generate_clip("hevc.mp4", &args) {
            Some(path) => assert_clip_decodes(&path),
            None => eprintln!("SKIPPED: HEVC test needs ffmpeg with libx265 on PATH"),
        }
    }

    #[test]
    fn decodes_vp9_in_webm_when_ffmpeg_has_libvpx_vp9() {
        let args = ["-c:v", "libvpx-vp9", "-b:v", "50k", "-pix_fmt", "yuv420p"];
        match generate_clip("vp9.webm", &args) {
            Some(path) => assert_clip_decodes(&path),
            None => eprintln!("SKIPPED: VP9 test needs ffmpeg with libvpx-vp9 on PATH"),
        }
    }

    #[test]
    fn missing_input_is_reported() {
        let error = probe(
            std::path::Path::new("definitely-missing-lwe.mp4"),
            0,
            HwAccel::Off,
        )
        .expect_err("probe must fail for a missing file");
        assert!(matches!(
            error,
            MediaError::Decode(_) | MediaError::Tool(_) | MediaError::Unsupported(_)
        ));
    }
}
