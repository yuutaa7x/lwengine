# Changelog

All entries here are under `Unreleased` until they land on `main`.

## Unreleased

### NFR-3 and NFR-5 plumbing

Carry out NFR-3 and NFR-5 (IRC request).

- NFR-3 is now GPU time per presented frame, not frame-drop rate. The old
  `MAX_DROP_PERCENT`/`NFR-3` labels in `lwe-bench` and the render loop were
  corrected.
- GPU timing: `lwe-render/src/timer.rs` (`FrameTimer`) uses two GPU timestamp
  queries per measured frame and non-blocking readback (`map_async` +
  `Maintain::Poll`) so the render thread never waits (INV-5). Reporting uses an
  EMA average (smoothing 0.1) plus a worst-frame max. Timing is `None` on
  devices without `TIMESTAMP_QUERY` / `TIMESTAMP_QUERY_INSIDE_ENCODERS`.
- Timestamp features are requested through a new `gpu::requested_features`
  helper used by both device-creation paths.
- NFR-5 endpoint is the first wallpaper on screen, whichever comes first:
  `set_desktop_wallpaper` returning `true`, or the first GPU frame presented.
  Recorded once via `State::note_first_frame()`; `Instant` for process start is
  captured as the first statement of `fn main()`.
- `lwe status` exposes `gpu_frame_ms`, `gpu_frame_max_ms`, and `startup_ms`
  (all optional, `#[serde(default)]`). The daemon fills them; the CLI prints
  `gpu frame:` and `startup:` lines.
- New `lwe-bench --scenario gpu --max-gpu-ms <ms>` samples the daemon's own GPU
  timing; the gate checks the median against the bound and reports the worst
  frame informationally.
- NFR-5 measured plumbing already showed it misses before this change: ~766 ms
  per start, of which ~274 ms was `restore_stale_wallpaper()` in
  `Win32Backend::new()` and ~326 ms was the apply path. Work continues on the
  two planned fixes (fast PNG encode and no eager stale restore); this commit
  lands the plumbing and the fast-encode change.

### NFR-5 fast PNG encode

`crates/lwe-media/src/image.rs: save_png` now encodes with
`PngEncoder::new_with_quality(..., CompressionType::Fast, FilterType::Sub)`
instead of `image.save_with_format`. No new dependency; `image` 0.25.10 is
already in the tree. The round-trip test still passes.

### NFR-5 stale restore moved out of startup

`crates/lwe-platform/src/win32/mod.rs` and `crates/lwe-daemon/src/render.rs`:

- `Win32Backend` no longer restores the stale wallpaper in `new()`. It keeps the
  backup path and restores it on shutdown only if the session never handed a new
  wallpaper to the OS.
- `DisplayBackend` gains `restore_desktop_wallpaper_on_exit`,
  `has_painted_this_session`, and `mark_painted` (Win32 only; no-op elsewhere).
- The daemon adopts the stale backup early in `render::run()` so a still-image
  start does not repaint the user's wallpaper and immediately replace it.
- Removed the duplicate `lwe_platform::detect()` call in `lwe-daemon/src/main.rs`
  that seeded `Snapshot` before `render::run()`. Release startup to
  `desktop wallpaper set` (`still.png`) dropped from ~779 ms to **~265.5 ms**,
  meeting **NFR-5** (≤ 500 ms).
- `lwe-daemon/src/render.rs`: `SetPaused(true)` now stops active video
  decoders, detaches GPU surfaces, and calls `release_gpu_if_idle()` so paused
  sessions drop the `wgpu::Device` (and driver memory mapping) instead of
  holding it idle; `SetPaused(false)` restores cached shader/video targets.
  Measured on 1080p60 video (`wp-1080p60.mp4`): Working Set drops from
  **347.1 MB** to **71.3 MB** (~276 MB freed) on `lwe pause`, and `lwe resume`
  restores playback cleanly. `reload_assignments` and `MonitorRemoved` also
  call `release_gpu_if_idle()` when no monitor needs the GPU.
- `lwe-daemon/src/render.rs`: `apply_image` now releases the cached `rgba`
  pixel buffer (`Vec<u8>`) after `show_as_desktop_wallpaper` hands the encoded
  PNG to Windows, avoiding retaining 8–33 MB of decoded image pixels on the
  heap for still wallpapers.
- `lwe-daemon/src/render.rs`: added `release_gpu_if_unused()` so
  `release_gpu_if_idle()` does not drop the `wgpu::Device` right after
  `video started` before the first video frame arrives.

### NFR-3/NFR-5 docs and tooling

- `docs/benchmarks.md` and `docs/guide.md` updated for NFR-3 and NFR-5.
- `CHANGELOG.md` refreshed for the above.
- Generated a 20 s 1920x1080 60 fps H.264 test clip for the NFR-3 run; it is
  intentionally not committed.

## Older

- NFR-1 committed (b64e922).
- NFR-4 private-working-set work committed (c5e4496).
