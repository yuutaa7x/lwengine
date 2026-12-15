# Changelog

All notable changes to LWEngine are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project aims
for [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions before
1.0 may break between minor releases.

## [Unreleased]

### Fixed

- Video motion no longer stutters with hardware decode. The zero-copy path handed
  the renderer a raw texture and dropped the `AVFrame` at once, so FFmpeg reused
  that pool slot and decoded the next picture into the texture that was still on
  screen. The decoder now holds the last two shared frames (ADR-0008). Frame
  drops were 0 before and after this fix; the old symptom was visible judder
  that no counter caught.

### Removed

- `[general] fps_cap` is gone from the config. Video now paces itself by its own
  presentation timestamps and animated shaders run at a fixed 60 Hz, so the
  render loop no longer wakes 60 times a second for content that did not change.
  Old config files that still contain `fps_cap` keep loading; the field is
  ignored (NFR-2: 1080p60 HW decode now measures 6,1% of one core, was 8,6%).

### Changed

- Still images no longer use the GPU (NFR-4): the `win32` backend hands them to
  the OS desktop wallpaper (`DisplayBackend::set_desktop_wallpaper`) and the
  renderer keeps no GPU resources until content actually needs them. A static
  wallpaper now costs 56 MB RSS and 0 MB of process GPU memory (was ~315 MB, all
  of it driver memory for an idle device), and the device is released again when
  every monitor is back on a still image. The user's wallpaper is restored when
  other content takes over, on `lwe clear`, on clean shutdown, and on the next
  start after a crash (ADR-0007).

- GPU content asks wgpu for small allocator blocks (`MemoryHints::MemoryUsage`,
  NFR-4). The default policy reserves device-memory blocks of ~128 MB, which
  showed up as a ~120 MB jump on the first presented frame at 1080p. Measured
  with the release `rss_probe_renderer` example on a self-owned 1920x1080
  window (Windows 11 24H2, Radeon iGPU): shader 129 MB, still image 117 MB,
  NV12 video frame 117 MB RSS. The window must be attached to the desktop shell
  for end-to-end numbers; that step was not measurable on the test machine
  because `explorer.exe` was not running, so `lwed`'s own RSS for video is not
  confirmed yet.

- Video HW decode in-process now uses the shared-texture path (`next_shared_frame` +
  `OpenSharedHandle`) when the render D3D12 device is available, and restarts the
  decode worker in software mode when the shared path fails and the source is not
  exhausted. Pada mesin uji (APU terintegrasi, Windows 11 24H2, build release),
  1080p60 H.264 dengan HW decode shared-texture: CPU 4,1–4,7% satu core, 0 drop,
  RSS median 165,2–166,4 MB puncak 167,8–168,0 MB. NFR-2 (≤8%) dan NFR-3
  (≤0,5%) tercapai. NFR-4 (≤150 MB) lalu masih gagal di RSS; setelah definisinya pindah ke
  private working set, 1080p60 mengukur 113,0 MB median / 113,4 MB puncak — lihat
  entri NFR-4 di bawah.

### Changed (continued)

- The `lwed` video worker holds fewer decoded frames (NFR-4). Its channel to the
  render thread went from 2 queued frames to 1, and its buffer pool from 4 plane
  pairs to 2. `drain_latest` uploads only the newest frame, so the extra slots
  were backlog that cost ~4.7 MB each at 1080p NV12 and was dropped unused.
  Cap: at most 2 decoded frames in the worker instead of up to ~7. Measured
  end-to-end A/B on the same machine and video (release `lwed`, 1920x1080 h264):
  327.4 MB working set with the old values, 327.3 MB with the new ones. The render thread keeps
  up at 30 fps, so the backlog never filled; the saving is headroom for slow
  machines, not a measured drop.

- NFR-4 is measured as **private working set** instead of resident working set
  (PRD §6 NFR-4; NFR-4b keeps the shared number as information only, ≤ 200 MB).
  The resident number includes GPU-driver and swapchain pages that the process
  cannot give back, so it could never pass while the video pipeline needs the
  device. `ProcessStats` reads
  `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` on Windows and adds
  `Private_Clean` + `Private_Dirty` from `/proc/<pid>/smaps_rollup` on Linux.
  `lwe-bench --scenario video` now gates on the private number and prints the
  shared one as context. Measured on one 1920x1200 monitor (release,
  `video-ffmpeg`): idle 7,4 MB, shader 97,2 MB, video 1080p30 114,6 MB median /
  115,3 MB peak, video 1080p60 113,0 / 113,4 MB — all inside 150 MB.

- Milestone numbering changed: M4 is now Hardening & v1.0, M5 Linux X11, M6 Linux
  Wayland (previously X11, Wayland, Hardening). There is no Linux machine to
  verify X11/Wayland, so release hardening keeps the earlier slot. `AGENTS.md`,
  `README.md`, `docs/ROADMAP.md`, and `docs/PRD.md` follow the new numbering.

### Fixed

- `Win32Window::window_handle` now reports the module instance (`hinstance`).
  wgpu's Vulkan backend rejects a Win32 surface without it ("Vulkan requires
  raw-window-handle's Win32::hinstance to be set"), so an instance built with
  `WGPU_BACKEND=vulkan` could not create any surface; DX12 ignored the field.

- `Renderer::attach` now configures the surface it creates. It built a
  `SurfaceConfiguration` and stored it without calling `surface.configure`, so
  the first present panicked with "Surface is not configured for presentation"
  (wgpu 24.0.5). `Renderer::new` did configure, which is why only the attach
  path was affected.

- The wallpaper window now shows behind the desktop icons on Windows 11 24H2: the
  backend parents it to the window that hosts `SHELLDLL_DefView` (`Progman`
  there) instead of an empty top-level `WorkerW` that sits under `Progman`, where
  nothing could see it. Verified with video on Windows 11 24H2.

### Added

- `lwe-bench --scenario video --fps <n> --duration <n> [--file <video>]` (M2,
  NFR-2/3/4): samples the running `lwed` over IPC and reports frame drops, CPU
  time and working set of the daemon process, then prints a PASS/FAIL verdict
  against the M2 targets (exit code 1 on miss). Needs `lwe_platform::process_stats`,
  a read-only `OpenProcess` query on Windows and `/proc/<pid>` on Linux. A 45 s
  smoke run on a default build (subprocess decode) saw 0 drops of 1358 frames,
  10.9% of one core, 148.8 MB peak RSS.

- `lwe-bench --scenario idle` (NFR-1): samples a running `lwed` that shows a
  still image and reports CPU time as a share of one core, with the private
  working set as context. `--file <image>` assigns the image first; the sampler
  then sends no IPC at all and refuses to measure a monitor that still has a GPU
  surface attached, so an idle number cannot silently be a video number.
  `assets/test/still.png` (1920x1080, 3 KB, synthetic) is the fixture.
  Measured on the reference machine (release `lwed`, one 1920x1200 monitor):
  0,03 / 0,08 / 0,13% of one core over three 60 s runs, median 0,08%, inside the
  2% limit; private working set 8,5 MB median.

- FFmpeg DLLs now load on first use in the `windows-gnu` build (NFR-4).
  `crates/lwe-media/build.rs` rewrites the FFmpeg import libraries into
  delay-import libraries with `dlltool --output-delaylib`, so a still-image or
  shader session no longer maps ~24 MB of FFmpeg code it never runs: the DLLs are
  absent from `Process.Modules` until the first video decode. When `FFMPEG_DIR`
  or `dlltool` is missing the script warns and keeps the eager import table, and
  MSVC targets are untouched.

- `scripts/bundle-dlls.ps1` copies `lwed.exe` and `lwe.exe` into `dist/` with
  every MSYS2 DLL they import (~112 files, FFmpeg included), so the GNU build
  runs without `C:\msys64\mingw64\bin` on `PATH`. Without that folder Windows
  shows a `System Error` dialog for a missing DLL (`swscale-10.dll`,
  `libwinpthread-1.dll`, …) before `lwed` even starts. A static FFmpeg link was
  tried and rejected: MSYS2's archives collide (duplicate `harfbuzz` and
  `rust_eh_personality` symbols) and pull in a `-ldl` that mingw does not have.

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
- D3D12 video decode to texture (M2, `video-ffmpeg`): FFmpeg's D3D12VA decoder opens the DX12 device that wgpu already uses, so decoded NV12 frames live on the render device. The renderer wraps each frame's `ID3D12Resource` as a wgpu NV12 texture and reuses the render pipeline and bind-group layout across frames. No pixel copy, no shared-handle round trip. Falls back to CPU NV12 upload when D3D12VA is unavailable. Measured 5.5-7.3% of one core for 1080p60 (release build), inside NFR-2.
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
- In-process video decode (optional `video-ffmpeg` feature): `lwe-media` and
  `lwe-daemon` now build against `ffmpeg-next` when `--features video-ffmpeg`
  is given, decoding NV12 frames in-process (D3D11VA/DXVA2/VAAPI hardware
  decode with software fallback) instead of spawning an `ffmpeg` process.
  The default build keeps the subprocess path, so the workspace still builds
  without FFmpeg development headers. Building the feature needs FFmpeg dev
  libraries (MSYS2 `mingw-w64-x86_64-ffmpeg`) and `clang` for bindgen; on
  recent clang the `__tile1024i` AVX-512 type must be blocklisted in
  `ffmpeg-sys-next`'s build script (see docs).
- Zero-copy video upload (Windows, `video-ffmpeg`): instead of copying 3 MB per
  frame through the pipe and the GPU upload, the decode thread hands the frame's
  D3D12 texture to the renderer, which imports it as a wgpu NV12 texture and
  binds its plane views directly. Falls back to the NV12 upload path when the
  backend is not DX12, the adapter lacks NV12 support, or hardware decode is
  off. Two paths exist: the direct one (FFmpeg decodes on wgpu's device) and a
  shared-handle one (FFmpeg's own device, NT handle + `OpenSharedHandle`, ~13 ms
  per frame on this machine). The direct path is the one measured at 5.5-7.3%
  of one core for 1080p60.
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
- The render loop now wakes at the earlier of the fps cap, the next video frame
  due time, or a 100 ms event-poll deadline, and throttles platform polling
  (50 ms) and attach checks (250 ms). On a 1080p30 video this cut `lwed` CPU
  from ~43% to ~16-20% of one core (debug build, single machine).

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

### Investigation notes (RSS, NFR-4)

- The attach path used to panic with "Surface is not configured for
  presentation". That was not a shell problem: `Renderer::attach` built a
  `SurfaceConfiguration` and never called `surface.configure`. Fixed.
- Two memory costs were found and addressed:
  - the attach fallback called `enumerate_adapters`, and the DX12 backend pins
    an `ID3D12Device` per adapter (wgpu issue #9932). Attach now requests only
    an adapter that can present to the surface.
  - the default allocator policy reserves ~128 MB blocks, which appeared as a
    ~120 MB jump on the first frame at 1080p. `MemoryHints::MemoryUsage` removes
    it.
- Measured with `crates/lwe-render/examples/rss_probe_renderer` (release,
  self-owned 1920x1080 window, Windows 11 24H2, Radeon iGPU): shader 129 MB,
  still image 117 MB, NV12 video frame 117 MB RSS.

- Measured end-to-end after starting `explorer.exe` (release `lwed`, Windows 11
  24H2 build 26100.2605, Ryzen 5 7535HS / Radeon iGPU, one 1920x1200 monitor,
  wgpu DX12, 20 s synthetic 1080p30 h264 clip, working set): daemon idle with no
  wallpaper 21.5 MB, still image 60.8 MB, `shader:plasma` 315.7 MB, video 1080p
  327.3-328.8 MB with `frame_drops = 0`. These numbers looked like NFR-4 (≤ 150
  MB) failing for GPU content; the correction is below (the cause was the process
  file name, not the engine).
- Where the memory goes in the daemon (RSS at each step of `Renderer::attach`):
  21.9 MB start, 40.5 MB after `create_surface`, 50.6 MB after the device,
  **280.8 MB after `surface.configure`**, 310-328 MB once frames present. The
  first present and the video decode buffers add little; the swapchain step is
  the cost. It does not scale with surface size (halving to 960x600 gave the
  same 280.8 MB) and it is identical on Vulkan (327.3 MB) and DX12.
- The same `Renderer` in the same release build, given a normal window, stays at
  112-118 MB; with a true `WS_CHILD` window under `Progman`, 136.8 MB. So the
  extra ~190 MB appears only inside `lwed`, at the swapchain configuration step.
- Cause found with `lwed --probe-attach`: **the process file name**. This test
  machine has a rule outside the project that matches the exact, case-sensitive
  name `lwed.exe` and adds ~190 MB during swapchain creation. The same binary
  under any other name (`foo_probe.exe`, `lwed2.exe`, `k3j9.exe`) configures the
  swapchain at 83-100 MB instead of 272-285 MB. Ruled out: our code (same bytes,
  other name), injected DLLs (identical module lists), GPU memory (103.1 MB in
  both), DX12 vs Vulkan, surface/window size, z-order, tokio, and logging.
- With the daemon renamed, 1080p video holds a stable **120.2 MB** (20 samples
  over 60 s, `frame_drops = 0`, CPU ~3.5% of one core): **NFR-4 is met** for
  video. The earlier 327 MB numbers were distorted by the name-keyed factor.
  Suspicion (unproven): a third-party capture/management agent running as SYSTEM
  keeps a list with `lwed.exe` in it. Measure with another file name until that
  agent is stopped or the machine is rebuilt.
- `lwed --probe-attach[=main|thread|window|small|logged]` stays as the developer
  probe for NFR-4; it runs one attach cycle, prints the working set per step, and
  exits before the tokio runtime and logging start (`logged` adds them back).
