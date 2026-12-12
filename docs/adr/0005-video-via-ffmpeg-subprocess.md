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
- Hardware decode still pays a download to system memory, so it is only used
  when the source is much larger than the output (see below).
- A misbehaving `ffmpeg` binary is another process we must kill on shutdown; the
  decoder kills and reaps the child in `Drop`.

## Hardware decode (D3D11VA)

`[media] hw_decode` selects the policy (`auto` by default, `off` to force the
CPU). With `auto`, every video is pre-flighted once with
`ffmpeg -hwaccel <candidate> -frames:v 1 -f null -`; a failure (unsupported
profile, no driver) silently falls back to software and the working decoder is
recorded in `VideoInfo::hwaccel`.

Because frames still have to come back to system memory for the pipe, hardware
decode only wins when the decoded frame is much bigger than the delivered frame.
`auto` therefore enables it only when `source_height / output_height >= 1.5`.
On the test machine a 1080p source with no downscale was ~10% *slower* with
hardware; the case it is meant for is 4K content on a smaller screen.

## Measurements (Ryzen/AMD iGPU, 1920x1200, release build)

Total CPU of `lwed` **plus** its `ffmpeg` child, averaged over 20 s. The child
does the decode, so counting only `lwed` hides most of the cost.

| Content | Output | Decode | Total CPU |
| --- | --- | --- | --- |
| 1080p30 H.264 | 1920x1080 | software | ~355% of one core |
| 1080p30 H.264 | 1920x1080 | d3d11va (forced) | ~389% of one core |
| 4K30 H.264 | 1280x720 | software | ~753% of one core |
| 4K30 H.264 | 1280x720 | d3d11va | ~365% of one core |

Hardware decode halves the 4K case but does not reach the M2 exit criteria
(≤ 8% of a core for 1080p60), because the pipe download and the RGBA upload per
frame now dominate. Next steps: zero-copy texture sharing instead of a pipe,
YUV sampling on the GPU, and a staging ring buffer.

## Revisit when

- `ffmpeg-next` builds cleanly on both our Windows targets (MSVC + GNU), or
- frames can be shared as GPU textures instead of copied through a pipe.
