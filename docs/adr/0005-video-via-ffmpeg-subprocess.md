# ADR-0005 — Video decoding through an external `ffmpeg` process

- Status: accepted (M2)
- Date: 2026-12-12
- Requirements: FR-2.2, FR-2.9, NFR-1, NFR-3

## Context

M2 needs to turn H.264/HEVC/VP9 files into RGBA frames at a known size, fast
enough for 1080p60, without blocking the render thread.

The PRD originally named `ffmpeg-next`, which links against FFmpeg's C libraries.
That has two costs we hit immediately:

- every build host needs FFmpeg **development** files plus a C toolchain;
- the MSVC import libraries shipped by common Windows FFmpeg builds do not link
  on the `windows-gnu` target this project builds with.

The machine used for testing only had an FFmpeg **binary** install (`ffmpeg.exe`,
`ffprobe.exe`), no headers or import libraries, so `ffmpeg-next` could not even
be compiled without installing a second toolchain.

## Decision

Decode video by running a local `ffmpeg` child process and reading raw frames
from its stdout pipe.

- `ffprobe -of json` reports source size, frame rate, and duration.
- `ffmpeg -f rawvideo -pix_fmt rgba -vf scale=W:H -fps_mode passthrough pipe:1`
  produces tightly packed RGBA8 frames, already scaled to `[media] max_height`
  (FR-2.9).
- The daemon reads whole frames on a worker thread, paces them by timestamp, and
  uploads them to a reused GPU texture.
- Frame buffers are returned to the worker after upload, so steady-state playback
  allocates nothing per frame.
- End of stream reopens the process, which gives a seamless loop.
- The binaries can be overridden with `LWE_FFMPEG` / `LWE_FFPROBE`; otherwise
  `ffmpeg` / `ffprobe` are resolved from `PATH`.

## Consequences

Good:

- The workspace keeps building with no C toolchain and no new native dependency.
- The same code path works on Windows and Linux.
- Scaling during decode means a 4K file on a 1080p screen never allocates a 4K
  buffer (measured below).

Bad:

- FFmpeg must be installed at runtime. With it missing, video wallpapers fail
  with an actionable error ("install FFmpeg and put it on PATH…") while images
  and shaders keep working.
- One extra copy per frame (kernel pipe → user buffer) versus in-process decode.
- Hardware decode is not used yet; CPU cost is higher than a DXVA path would be.
- A misbehaving `ffmpeg` binary is another process we must kill on shutdown; the
  decoder kills and reaps the child in `Drop`.

## Measurements (Ryzen/AMD iGPU, 1920x1200, release build)

| Content | Decode size | `lwed` CPU | RSS |
| --- | --- | --- | --- |
| 1080p30 H.264 | 1920x1080 | ~77% of one core | ~206 MB |
| Same, `max_height = 720` | 1280x720 | ~41% of one core | ~198 MB |
| 4K30 H.264, `max_height = 720` | 1280x720 | ~41% of one core | ~198 MB |

These numbers miss the M2 exit criteria (≤ 8% of a core for 1080p60) and are the
baseline for the next steps: hardware decode, YUV sampling on the GPU, and a
staging ring buffer instead of `write_texture` per frame.

## Revisit when

- `ffmpeg-next` builds cleanly on both our Windows targets (MSVC + GNU), or
- the subprocess copy becomes the bottleneck after hardware decode lands.
