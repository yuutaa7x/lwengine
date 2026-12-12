# Changelog

All notable changes to LWEngine are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project aims
for [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions before
1.0 may break between minor releases.

## [Unreleased]

### Added

- `lwe library add|remove|list|scan` (M2, FR-1.3/FR-5.1): library folders live in
  `[general] library`; paths must exist and be folders, duplicates are rejected,
  and `scan` counts supported image/video files off the async threads. New files
  are picked up by a manual scan; the watcher is not wired into the daemon yet.
  The IPC protocol is now version 3.
- Library index and folder watcher (M2, FR-1.3): `lwe_media::library` keeps a JSON
  index (path, kind, size, mtime) in the cache directory and rebuilds it when the
  cache is missing, corrupt, or built for a different folder list. A watcher
  thread coalesces filesystem bursts into one event per 500 ms and stops within
  one 100 ms tick. It is a library module only; the daemon still uses manual
  scans.
- AVIF stills (M2, FR-2.1): `.avif` files load like any other image, with or
  without an alpha channel, and respect `[media] max_height` (FR-2.9). AVIF
  decodes through the `ffmpeg` process the video path already uses, because the
  `image` crate only ships an AVIF encoder; PNG, JPEG, and WebP stay in-process.
  ADR-0006 records the trade-off.
- Video wallpapers (M2, first slice): `lwe set video:<file>` plays MP4/MOV/WebM
  via a local `ffmpeg` process, loops seamlessly, and paces frames by timestamp.
- Hardware video decoding (D3D11VA, `[media] hw_decode = "auto"`): pre-flighted
  per file, used when the source is at least 1.5x taller than the output, and
  falls back to software silently. Measured total CPU for 4K30 at 720p: ~753%
  to ~365% of one core.
- Auto-downscale (FR-2.9): `[media] max_height` caps decoded height for video and
  images. `0` (default) follows the monitor, so a 4K file on a 1080p screen is
  decoded at 1080p. A 720 cap roughly halved CPU in testing.
- ADR-0005 documents why decoding runs through a subprocess instead of linking
  FFmpeg.
- Windows desktop attachment (M1): the `win32` backend parents a child window to
  the `WorkerW` behind `SHELLDLL_DefView`, so the wallpaper renders behind the
  desktop icons without appearing in Alt+Tab or the taskbar.
- Still-image wallpapers (PNG, JPEG, WebP) with `cover`/`contain`/`stretch` fit
  modes, and single-pass WGSL shader wallpapers with file hot-reload.
- `lwe set`, `lwe pause`, `lwe resume`, and `lwe reload` commands, plus
  `lwe status --json` reporting attached monitors.
- Frame-drop counter (NFR-3): `lwe status` (and `--json`) now reports
  `frame drops`, counting decoded video frames discarded by the drop-oldest
  backlog policy. `Snapshot` and IPC `Status` carry the value (protocol 3,
  default 0 for older daemons).
- Shell watchdog: an `explorer.exe` restart is detected within ~0.5 s and
  surfaces are rebuilt automatically.
- ADR-0004 documents the Win32 attachment design, including its deviations.

### Changed

- Surface present mode is now chosen from the adapter's capabilities, preferring
  Mailbox and falling back to Fifo. AutoVsync busy-waits on some drivers and
  burned ~4% of a core on the render thread; Mailbox removes that wait without
  giving up vsync on drivers that only offer Fifo.
- Hardware video decode is no longer limited to sources at least 1.5x taller
  than the output. With the NV12 pipe the download to system memory is cheap
  enough to win at 1:1 too: 1080p60 falls from 39.7–41.8% to 25.2–27.6% of one
  core, and 1080p30 from 20.3–22.5% to 13.3–13.8% (`docs/benchmarks.md`).
  `hw_decode = "off"` still forces software decoding.
- Video frames reach the GPU as NV12 instead of RGBA: the CPU copies 1.5 bytes
  per pixel into two plane textures and the shader converts to RGB. Measured
  1080p30 software decode on one machine: 164% of one core before, 35–39%
  after (see `docs/benchmarks.md`).
- The video worker paces frames to the source frame rate. Without this the pipe
  drains as fast as the CPU allows, so `ffmpeg` decodes ahead of playback and
  only burns power.
- Video targets are redrawn only when a new frame arrives, so a 30 fps source is
  presented 30 times per second instead of once per loop tick.

### Fixed

- Resizing a video surface no longer zeroes the fit transform, which used to
  stretch the picture after a display mode change.
- The NV12 fragment shader mixes `vec3` and scalar arguments in `clamp`, which
  fails validation; the pipeline now compiles.

- The wallpaper window is inserted directly below `SHELLDLL_DefView` instead of
  the bottom of `Progman`'s z-order. On Windows 11 the desktop wallpaper is
  painted by a full-size `WorkerW` sibling, so the old placement left our window
  invisible behind it.
- Surface contents are only redrawn when they change (or for shaders), instead
  of presenting every monitor at `fps_cap` even when nothing moved.
- The renderer rebinds to an adapter that can present to the wallpaper window
  when the first adapter (Vulkan) cannot, then re-uploads cached content.
- A destroyed wallpaper window no longer panics the render thread; surfaces are
  checked for liveness and skipped until the daemon rebuilds them.
- A failed attach after a shell restart is retried with exponential backoff
  (250 ms to 2 s) instead of waiting for a display event.

### Known gaps

- AVIF is now decoded, but only when `ffmpeg`/`ffprobe` are on `PATH`.
- Video and AVIF stills need `ffmpeg`/`ffprobe` on `PATH`. The library watcher
  exists in `lwe-media` but the daemon does not consume it yet, so new files
  still need a manual `lwe library scan`.
- Multi-monitor and mixed-DPI setups are untested.
- Linux (x11, wayland) still uses the headless backend.
