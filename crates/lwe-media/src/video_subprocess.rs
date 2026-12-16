use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};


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

pub fn probe(path: &Path, max_height: u32, hw: HwAccel) -> Result<VideoInfo, MediaError> {
    let output = Command::new(probe_program())
        .args([
            "-v", "error", "-select_streams", "v:0", "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate:format=duration",
            "-of", "json",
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

    let hwaccel = match hw {
        HwAccel::Off => None,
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

// Remove the earlier bad probe stub by not using it; but we defined a `probe`
// above already? We defined `probe` first with wrong HwAccel path. That won't
// compile. Let me instead only keep probe_inner and alias.
// (The duplicate will fail. Instead, delete the first probe fn.)

/// A running `ffmpeg` pipe that yields NV12 frames one at a time.
pub struct VideoDecoder {
    child: Child,
    /// Raw frame pipe. No `BufReader`: it would copy every frame one extra time,
    /// and a 1080p NV12 frame is 3 MB. A caller may hand in its own pipe (see
    /// [`VideoDecoder::open_with`]) so the kernel buffer is big enough to
    /// deliver a frame in a few reads.
    stdout: Box<dyn Read + Send>,
    width: u32,
    height: u32,
    luma_bytes: usize,
    chroma_bytes: usize,
}

impl fmt::Debug for VideoDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoDecoder")
            .field("size", &(self.width, self.height))
            .finish_non_exhaustive()
    }
}

impl VideoDecoder {
    pub fn open(path: &Path, info: &VideoInfo) -> Result<Self, MediaError> {
        Self::open_with(path, info, None)
    }

    /// Open a decoder, writing the child's stdout into `pipe` when given.
    ///
    /// The caller builds the pipe (for example with
    /// `lwe_platform::piped_child_stdout`) so it can size the kernel buffer:
    /// a default pipe delivers a 3 MB frame in ~60 reads, which costs CPU at
    /// 30 fps. Passing `None` uses `Stdio::piped`.
    pub fn open_with(
        path: &Path,
        info: &VideoInfo,
        pipe: Option<(Stdio, File)>,
    ) -> Result<Self, MediaError> {
        let size = format!("{}:{}", info.width, info.height);
        let mut child = Command::new(decode_program());
        child.args(["-v", "error", "-nostdin", "-threads", "1"]);
        if let Some(hwaccel) = info.hwaccel {
            child.args(["-hwaccel", hwaccel]);
        }
        child
            .arg("-i")
            .arg(path)
            .args([
                "-an", "-sn",
                "-vf", &format!("scale={size}:flags=fast_bilinear,format=nv12"),
                "-f", "rawvideo", "-pix_fmt", "nv12",
                "-fps_mode", "passthrough", "pipe:1",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::piped());
        let mut given = None;
        match pipe {
            Some((stdio, reader)) => {
                child.stdout(stdio);
                given = Some(reader);
            }
            None => {
                child.stdout(Stdio::piped());
            }
        }
        let mut child = child.spawn().map_err(|error| {
            MediaError::Tool(format!(
                "spawning `{}` (install FFmpeg and put it on PATH, or set LWE_FFMPEG): {error}",
                decode_program()
            ))
        })?;
        let stdout: Box<dyn Read + Send> = match given {
            Some(reader) => {
                // Wrap the caller-provided pipe with a 1 MB BufReader to turn many
                // small reads into fewer larger ones. The extra copy is small
                // relative to a 3 MB NV12 frame and saves CPU on read syscalls.
                Box::new(std::io::BufReader::with_capacity(1 << 20, reader))
            }
            None => Box::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| MediaError::Tool("ffmpeg produced no stdout pipe".to_owned()))?,
            ),
        };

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

    /// The pipe decoder always starts at the first frame; seeking is not
    /// supported, so this reports `false` without consuming frames.
    pub const fn seek_to_seconds(&mut self, _seconds: f64) -> bool {
        false
    }

    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        self.next_frame_with(None, None)
    }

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

    fn reap(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        self.reap();
    }
}

fn reusable(buffer: Option<Vec<u8>>, len: usize) -> Vec<u8> {
    match buffer {
        Some(buffer) if buffer.len() == len => buffer,
        _ => vec![0; len],
    }
}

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
