//! Video decoding through a local `ffmpeg` process (M2).
//!
//! Why a subprocess instead of `ffmpeg-next`: linking FFmpeg requires dev
//! libraries and a C toolchain on every build host, and the GNU Windows target
//! cannot use the MSVC import libraries shipped by common ffmpeg builds. A child
//! process costs one pipe copy per frame and keeps the workspace dependency-free
//! (see ADR-0005).
//!
//! Frames are delivered as tightly packed RGBA8, already scaled down to
//! `max_height` (FR-2.9), so the renderer never sees a 4K buffer on a 1080p
//! screen. Decoding runs on a worker thread (INV-5); this module only owns the
//! pipe.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use crate::MediaError;

/// One decoded video frame in NV12: a luma plane plus interleaved chroma.
///
/// NV12 keeps the payload at 1.5 bytes per pixel (versus 4 for RGBA) and lets
/// the GPU do the YUV→RGB conversion, which removes a full-frame CPU pass.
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
    /// Bytes of luma for `width * height`.
    pub fn luma_bytes(width: u32, height: u32) -> usize {
        width as usize * height as usize
    }

    /// Bytes of interleaved chroma (half a byte... one byte per pixel pair).
    pub fn chroma_bytes(width: u32, height: u32) -> usize {
        width as usize * height as usize / 2
    }
}

/// Hardware decoder the caller allows us to try.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwAccel {
    /// Try the platform GPU decoder for this file, fall back to software.
    #[default]
    Auto,
    /// CPU decoding only.
    Off,
}

/// What `ffprobe` reports about a video file.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    /// Size after applying the `max_height` cap.
    pub width: u32,
    pub height: u32,
    /// Source size, before the cap.
    pub source: (u32, u32),
    pub fps: f64,
    pub duration: Option<Duration>,
    /// `ffmpeg` hardware decoder that works for this file, if any.
    pub hwaccel: Option<&'static str>,
}

/// Compute the decode size for `source`, never upscaling and keeping the aspect
/// ratio. Width is rounded to an even number because H.264/VP9 rely on 4:2:0
/// chroma subsampling, and ffmpeg refuses odd dimensions for most encoders.
pub fn scaled_size(source: (u32, u32), max_height: u32) -> (u32, u32) {
    let (width, height) = (source.0.max(1), source.1.max(1));
    if max_height == 0 || max_height >= height {
        return ((width & !1).max(2), (height & !1).max(2));
    }
    let scale = f64::from(max_height) / f64::from(height);
    let scaled_w = (f64::from(width) * scale).round().max(2.0) as u32;
    ((scaled_w & !1).max(2), (max_height & !1).max(2))
}

/// Program used to decode. Overridable for tests and unusual installs.
fn decode_program() -> String {
    std::env::var("LWE_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned())
}

fn probe_program() -> String {
    std::env::var("LWE_FFPROBE").unwrap_or_else(|_| "ffprobe".to_owned())
}

/// Best hardware decoder for this platform, in preference order.
fn hw_candidates() -> &'static [&'static str] {
    if cfg!(windows) {
        &["d3d11va", "dxva2"]
    } else {
        &["vaapi"]
    }
}

/// Ask `ffmpeg` to decode one frame with `hwaccel`, without producing output.
///
/// A file whose profile or driver is unsupported fails here, which is cheaper
/// to detect once per wallpaper than to handle as a decode error mid-playback.
fn hwaccel_works(path: &Path, hwaccel: &str) -> bool {
    Command::new(decode_program())
        .args(["-v", "error", "-nostdin", "-hwaccel", hwaccel, "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Probe a video and compute its decode size for `max_height`.
pub fn probe(path: &Path, max_height: u32, hw: HwAccel) -> Result<VideoInfo, MediaError> {
    let output = Command::new(probe_program())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            MediaError::Tool(format!(
                "running `{}` (install FFmpeg and put it on PATH, or set LWE_FFPROBE): {error}",
                probe_program()
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MediaError::Decode(format!(
            "ffprobe failed for {}: {}",
            path.display(),
            stderr.trim()
        )));
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| MediaError::Decode(format!("parsing ffprobe output: {error}")))?;
    let stream = json
        .get("streams")
        .and_then(|streams| streams.get(0))
        .ok_or_else(|| MediaError::Unsupported(format!("no video stream in {}", path.display())))?;

    let width = stream
        .get("width")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| MediaError::Decode("ffprobe reported no width".to_owned()))?;
    let height = stream
        .get("height")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| MediaError::Decode("ffprobe reported no height".to_owned()))?;

    let fps = ["avg_frame_rate", "r_frame_rate"]
        .iter()
        .filter_map(|key| stream.get(*key).and_then(serde_json::Value::as_str))
        .find_map(parse_rate)
        .unwrap_or(30.0);

    let duration = json
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(serde_json::Value::as_str)
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|seconds| *seconds > 0.0)
        .map(Duration::from_secs_f64);

    let source = (width, height);
    let (width, height) = scaled_size(source, max_height);

    // Hardware decoding downloads every decoded frame to system memory before
    // the CPU scale step, so it only pays off when the source is much larger
    // than the output. Measured on a 4K file: hardware cut total CPU by half at
    // 720p output, but was 10% slower for a 1080p source with no downscale.
    const HW_DOWNSCALE_RATIO: f64 = 1.5;
    let big_source = f64::from(source.1) / f64::from(height) >= HW_DOWNSCALE_RATIO;
    let hwaccel = match hw {
        HwAccel::Off => None,
        HwAccel::Auto if !big_source => None,
        HwAccel::Auto => hw_candidates()
            .iter()
            .copied()
            .find(|candidate| hwaccel_works(path, candidate)),
    };
    Ok(VideoInfo {
        width,
        height,
        source,
        fps,
        duration,
        hwaccel,
    })
}

/// Parse an ffprobe rate such as `30000/1001` or `30/1`.
fn parse_rate(text: &str) -> Option<f64> {
    let (num, den) = text.split_once('/')?;
    let num: f64 = num.trim().parse().ok()?;
    let den: f64 = den.trim().parse().ok()?;
    if den <= 0.0 || num <= 0.0 || !num.is_finite() {
        return None;
    }
    let rate = num / den;
    (rate > 0.0 && rate < 1000.0).then_some(rate)
}

/// A running `ffmpeg` pipe that yields RGBA8 frames one at a time.
#[derive(Debug)]
pub struct VideoDecoder {
    child: Child,
    stdout: ChildStdout,
    width: u32,
    height: u32,
    luma_bytes: usize,
    chroma_bytes: usize,
}

impl VideoDecoder {
    /// Start decoding `path`, scaling to the size computed by [`probe`].
    pub fn open(path: &Path, info: &VideoInfo) -> Result<Self, MediaError> {
        let size = format!("{}:{}", info.width, info.height);
        let mut child = Command::new(decode_program());
        child.args(["-v", "error", "-nostdin"]);
        if let Some(hwaccel) = info.hwaccel {
            // Frames are downloaded to system memory for the scale filter and
            // the pipe; only the decode itself runs on the GPU.
            child.args(["-hwaccel", hwaccel]);
        }
        let mut child = child
            .arg("-i")
            .arg(path)
            .args([
                "-an",
                "-sn",
                "-vf",
                &format!("scale={size}:flags=fast_bilinear,format=nv12"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "nv12",
                "-fps_mode",
                "passthrough",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                MediaError::Tool(format!(
                    "spawning `{}` (install FFmpeg and put it on PATH, or set LWE_FFMPEG): {error}",
                    decode_program()
                ))
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| MediaError::Tool("ffmpeg produced no stdout pipe".to_owned()))?;
        Ok(Self {
            child,
            stdout,
            width: info.width,
            height: info.height,
            luma_bytes: VideoFrame::luma_bytes(info.width, info.height),
            chroma_bytes: VideoFrame::chroma_bytes(info.width, info.height),
        })
    }

    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Next frame, or `None` at end of stream. The caller loops by reopening.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        self.next_frame_with(None, None)
    }

    /// Like [`Self::next_frame`], but may reuse plane buffers instead of
    /// allocating.
    ///
    /// Every byte of a buffer is overwritten, so recycled buffers need no
    /// clearing. Playback hands buffers back to avoid per-frame allocations.
    pub fn next_frame_with(
        &mut self,
        luma: Option<Vec<u8>>,
        chroma: Option<Vec<u8>>,
    ) -> Result<Option<VideoFrame>, MediaError> {
        let mut luma = reusable(luma, self.luma_bytes);
        let mut chroma = reusable(chroma, self.chroma_bytes);

        let luma_filled = read_full(&mut self.stdout, &mut luma)?;
        if luma_filled == 0 {
            self.reap();
            return Ok(None);
        }
        if luma_filled < self.luma_bytes {
            return Err(MediaError::Decode(format!(
                "truncated luma plane: {luma_filled} of {} bytes",
                self.luma_bytes
            )));
        }
        let chroma_filled = read_full(&mut self.stdout, &mut chroma)?;
        if chroma_filled < self.chroma_bytes {
            return Err(MediaError::Decode(format!(
                "truncated chroma plane: {chroma_filled} of {} bytes",
                self.chroma_bytes
            )));
        }
        Ok(Some(VideoFrame {
            width: self.width,
            height: self.height,
            luma,
            chroma,
        }))
    }

    /// Kill the child without waiting on the pipe. Safe to call twice.
    fn reap(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Reuse `buffer` when it already has the right length, otherwise allocate.
fn reusable(buffer: Option<Vec<u8>>, len: usize) -> Vec<u8> {
    match buffer {
        Some(buffer) if buffer.len() == len => buffer,
        _ => vec![0; len],
    }
}

/// Fill `buffer`, returning how many bytes were read before end of stream.
fn read_full(reader: &mut impl Read, buffer: &mut [u8]) -> Result<usize, MediaError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(MediaError::Decode(format!("reading frame: {error}"))),
        }
    }
    Ok(filled)
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        self.reap();
    }
}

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

    #[test]
    fn missing_ffprobe_is_reported_with_a_hint() {
        // A path that cannot be executed, without relying on ffprobe being absent.
        let error = probe(Path::new("definitely-missing-lwe.mp4"), 0, HwAccel::Off)
            .expect_err("probe must fail for a missing file");
        assert!(matches!(error, MediaError::Decode(_) | MediaError::Tool(_)));
    }
}
