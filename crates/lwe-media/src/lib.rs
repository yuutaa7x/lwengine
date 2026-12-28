//! Frame sources for wallpapers.
//!
//! Still images are decoded in-process ([`image`]); video is decoded by a local
//! `ffmpeg` child process ([`video`]) by default, or in-process through
//! `ffmpeg-next` when the `video-ffmpeg` feature is enabled. Both hand frames
//! to the render thread as tightly packed NV12, downscaled to the configured
//! maximum height (FR-2.9).
//! Decoding never runs on the render thread (INV-5).
//!
//! [`library`] keeps a cached index of the configured folders and watches them
//! for new files (FR-1.3); it never decodes anything.

use std::time::Duration;

pub mod image;
pub mod library;
pub mod package;
pub mod steam_workshop;
pub mod thumbnail;
pub mod video;

/// One decoded frame in tightly packed RGBA8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// Presentation timestamp, used for frame pacing.
    pub pts: Duration,
}

impl Frame {
    /// Validate dimensions and buffer length.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>, pts: Duration) -> Result<Self, MediaError> {
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|pixels| pixels.checked_mul(4));
        match expected {
            Some(expected) if expected == rgba.len() => Ok(Self {
                width,
                height,
                rgba,
                pts,
            }),
            Some(expected) => Err(MediaError::BufferSize {
                width,
                height,
                expected,
                actual: rgba.len(),
            }),
            None => Err(MediaError::BufferSize {
                width,
                height,
                expected: 0,
                actual: rgba.len(),
            }),
        }
    }
}

/// Static description of a source, available before the first frame.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    /// `image`, `video`, or `shader`.
    pub kind: &'static str,
    pub size: Option<(u32, u32)>,
    pub fps: Option<f32>,
    pub duration: Option<Duration>,
}

/// Produces frames for exactly one wallpaper instance.
pub trait FrameSource: Send {
    fn describe(&self) -> SourceInfo;

    /// Return the next frame, or `None` when the source is exhausted (a static
    /// image returns `None` after its single frame).
    fn next_frame(&mut self) -> Result<Option<Frame>, MediaError>;
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("frame buffer for {width}x{height} must be {expected} bytes, got {actual}")]
    BufferSize {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
    #[error("unsupported media: {0}")]
    Unsupported(String),
    #[error("decode failed: {0}")]
    Decode(String),
    #[error("external tool unavailable: {0}")]
    Tool(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_matching_buffer() {
        let frame = Frame::new(2, 2, vec![0; 16], Duration::ZERO).expect("must accept");
        assert_eq!(frame.width, 2);
    }

    #[test]
    fn rejects_wrong_buffer_size() {
        let error = Frame::new(2, 2, vec![0; 15], Duration::ZERO).expect_err("must reject");
        match error {
            MediaError::BufferSize {
                expected, actual, ..
            } => {
                assert_eq!(expected, 16);
                assert_eq!(actual, 15);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
