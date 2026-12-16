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
- Hardware decode still pays a download to system memory (see below).
- A misbehaving `ffmpeg` binary is another process we must kill on shutdown; the
  decoder kills and reaps the child in `Drop`.

## Hardware decode (D3D11VA)

`[media] hw_decode` selects the policy (`auto` by default, `off` to force the
CPU). With `auto`, every video is pre-flighted once with
`ffmpeg -hwaccel <candidate> -frames:v 1 -f null -`; a failure (unsupported
profile, no driver) silently falls back to software and the working decoder is
recorded in `VideoInfo::hwaccel`.

Because frames still have to come back to system memory for the pipe, hardware
decode was once enabled only when `source_height / output_height >= 1.5`: while
the pipe carried RGBA, a 1080p source with no downscale was ~10% *slower* with
hardware.

That rule is gone. The pipe now carries NV12 (1.5 bytes per pixel, not 4), so
the download is cheaper and hardware decode wins at 1:1 too: 1080p30 fell from
20.3–22.5% to 13.3–13.8% of one core, and 1080p60 from 39.7–41.8% to
25.2–27.6%. `auto` now tries the candidates for every file and keeps software
decode only when the pre-flight probe fails.

## Measurements (Ryzen/AMD iGPU, 1920x1200, release build)

Total CPU of `lwed` **plus** its `ffmpeg` child, averaged over 20 s. The child
does the decode, so counting only `lwed` hides most of the cost.

Measured while the pipe still carried RGBA (superseded, kept for history):

| Content | Output | Decode | Total CPU |
| --- | --- | --- | --- |
| 1080p30 H.264 | 1920x1080 | software | ~355% of one core |
| 1080p30 H.264 | 1920x1080 | d3d11va (forced) | ~389% of one core |
| 4K30 H.264 | 1280x720 | software | ~753% of one core |
| 4K30 H.264 | 1280x720 | d3d11va | ~365% of one core |

With the NV12 pipe and frame pacing (`docs/benchmarks.md`): 1080p60 costs
25.2–27.6% of one core with d3d11va and 39.7–41.8% in software. The M2 exit
criteria (≤ 8%) are still missed, but the remaining cost is now `lwed` itself
(~18% at 1080p60) rather than decode (~9%). Next steps: staging ring buffer,
zero-copy texture sharing instead of a pipe, and cheaper per-frame upload.

## Addendum (2026-12-16): shipped Windows build uses in-process `video-ffmpeg`

The Windows release is built with `--features video-ffmpeg`, which decodes
through `ffmpeg-next` in-process (see the D3D12/no-copy work in
`docs/benchmarks.md`) and bundles the transitive MSYS2 FFmpeg DLLs next to the
exes via `scripts/bundle-dlls.ps1`. In that build a user needs no external
`ffmpeg.exe`/`ffprobe.exe`; the same feature also enables in-process AVIF
decoding (ADR-0006 addendum) and GUI thumbnails
(`lwe_media::thumbnail::load_thumbnail`). The FFmpeg DLLs are delay-loaded, so
image-only runs do not pay their load cost.

The subprocess decoder remains the default build (no C toolchain or FFmpeg dev
libraries required) and the fallback when `video-ffmpeg` is not enabled. The
GNU release layout notes still apply: the bundled DLLs must stay next to the
exes.

## Revisit when

- `ffmpeg-next` builds cleanly on both our Windows targets (MSVC + GNU), or
- frames can be shared as GPU textures instead of copied through a pipe.
