# Changelog

All entries here are under `Unreleased` until they land on `main`.

## Unreleased

### GUI: right selection panel, Apply popup, Settings, free resize

- The Library page no longer shows the always-visible Apply wallpaper card or
  the Custom spec field. Selecting a wallpaper slides a right-hand panel in
  from the right with Apply, Compress & resize, Clear all, and Delete file.
- Apply is one button that opens a popup to pick the fit (cover/contain/
  stretch/center) and the target monitor (all monitors or one monitor).
- Compress & resize takes any width and height, has a **Maintain aspect ratio**
  checkbox, and center-crops the frame to fill the target instead of padding,
  so a 16:9 video resized to 16:10 has no black bars.
- Left sidebar now has Library, Settings, and Status. Settings holds Appearance
  (Dark mode, Windows accent), Library folders (Add folder/Scan/Remove),
  Monitors, and Power & Media.
- Sidebar Refresh and Pause/Resume buttons sit side by side, left to right.

### CI and release automation

- CI now runs on Windows only; Linux CI is deferred until the X11/Wayland
  backends land. Fixed the rustfmt and clippy issues that failed CI.
- The Windows installer workflow is merged into `.github/workflows/ci.yml`.
  After the format/clippy/test/build job passes on a push to `main`, the
  `package-windows` job bumps the patch number from the latest `vX.Y.Z` tag
  (for example `v0.9.56` -> `v0.9.57`), builds the portable ZIP, setup EXE, and
  `SHA256SUMS.txt`, and publishes them to a new GitHub release for that tag,
  so the GUI update check can find it. Pushing a `v*` tag manually builds and
  publishes that tag. The release build uses the vendored `ffmpeg-sys-next`
  patch for clang 21+ AVX-512 headers.

### Library dedupe, monitor resize, and opt-in updates

- The Library tab probes video resolutions and automatically detects duplicate
  clips by normalized filename (resolution/ezgif derivatives) or a perceptual
  thumbnail hash. A **Duplicate videos** section groups copies with the smaller
  resolution first and the larger resolution below; every video tile shows its
  resolution.
- Added **Compress & resize to monitor**: resizes and H.264-compresses the
  selected video to the target monitor chosen in the Library/Monitors tab
  (letterboxed, no audio) into a new `*-WxH.mp4` file, never overwriting an
  existing file, then rescans the library. Release bundles also include
  `ffmpeg.exe`/`ffprobe.exe` (alongside the FFmpeg DLLs) so it works without a
  system FFmpeg install.
- Added opt-in update checks in **Power & Media** (`[updates]`, ADR-0013):
  checks GitHub releases for `stable`/`beta`, shows release notes, downloads the
  setup EXE with `curl`, verifies `SHA256SUMS.txt`, and launches the Inno Setup
  installer. Auto-check only runs when `enabled = true`.
- Windows release builds now embed `LWE_VERSION`/`LWE_RELEASE_TAG` from the
  release tag and name the ZIP/setup EXE with that version instead of the
  workspace `0.1.0`.
- Local builds resolve the version from the nearest git tag when
  `LWE_VERSION` is unset, and `lwe --version`, `lwed --version`, and
  `lwe-gui --help` report that embedded version instead of the Cargo
  placeholder.

### WacOS live backdrop support and fullscreen pause fix

- Added a cross-process frame tap (ADR-0012): two named D3D11 BGRA8 shared
  textures plus a named sequence mapping (`Local\LWEngine.FrameTap.v1`). The
  wgpu renderer imports both slots on DX12 and copies each presented frame
  before `Present`; the native D3D11 video presenter mirrors its back buffer
  into the same ring. WacOS can draw the live wallpaper as a backdrop layer
  and falls back when LWEngine pauses, detaches, or closes.
- Fullscreen pause detection no longer treats WacOS desktop windows
  (`SequoiaMesa*`) or desktop shell windows (`Progman`, `WorkerW`,
  `Shell_TrayWnd`) as a fullscreen application, so LWEngine keeps playing
  while WacOS is the active desktop.

### GUI: Fluent settings rework and tray menu (FR-5.5, FR-5.6)

- Reworked `lwe-gui` into a Windows 11 Settings-style Fluent window: left
  navigation rail (collapsible to icon-only with tooltips), rounded cards,
  status bar, and animated sidebar/page transitions and control hover/toggle
  states.
- The initial theme follows the Windows light/dark setting; sidebar switches
  toggle **Dark mode** and **Windows accent** (accent colour read from the
  Settings accent registry value, falling back to `DWM\AccentColor`).
- Bundled SF Pro Rounded (Regular/Semibold) as the GUI font, with the egui
  default fonts as fallback and system monospace for paths.
- Fixed the Library apply card layout and made the tray menu fully stateful:
  status line, Pause/Resume enabled from daemon state, Show window restores
  hidden and minimized windows, left click/double click opens the window, Open
  config/folder fall back to the default config path, and Exit removes the tray
  icon and quits.
- Tray actions now work while the window is hidden in the tray: tray events
  and a periodic hidden wake reach the eframe event loop, so Show, Pause/Resume,
  Open config/folder, and Exit take effect without restoring the window first.
  `lwe-gui --minimized` also stays hidden after its first frame.

### M4 hardening: image crossfade, `.lwe` packages, cargo deny (FR-1.6, FR-2.5)

- Still images now crossfade too (FR-1.6): during a transition the incoming and
  outgoing images render on the GPU, and when the fade ends the image goes back
  to the OS desktop wallpaper (ADR-0007 addendum). Works for image→image and
  image↔shader; image↔native video on Windows remains a hard cut.
- Content packages `.lwe` (FR-2.5, ADR-0011): a zip with `manifest.toml` and
  assets, assigned with `package:<file>.lwe`. Kinds `shader`, `image`, and
  `video`; the loader extracts safely into the cache directory. The library
  index recognizes `.lwe` files, and the GUI shows them as `PACKAGE` tiles.
- Added `deny.toml` and ran `cargo deny check` for the dependency, license,
  advisory, and source audit.

### M3 beta packaging and docs (FR-6.1, FR-7.1)

- `lwe autostart on` and the Windows installer now start `lwe-gui.exe
  --minimized` when the GUI is present (the GUI starts `lwed` and sits in the
  tray); `lwed.exe` stays the fallback when the GUI is missing.
- `scripts/package-windows.ps1` writes `SHA256SUMS.txt` next to the portable ZIP
  and installer EXE, and both artifacts include `CHANGELOG.md`.
- Added GitHub issue templates (bug report, feature request) for the beta
  channel.
- Added `docs/config-reference.md`; updated WorkerW troubleshooting in
  `docs/quickstart-win.md` (desktop icon toggle, Windows 11 24H2 still images,
  DPI manifest note).
- Verified the per-user installer and portable ZIP: silent install/uninstall
  removes the install dir, Run value, and uninstall key while keeping the user
  config.

### Desktop wallpaper restore

- `lwed` now reads the desktop wallpaper currently in use at every start and
  restores that one when still images stop being shown or on exit. The cached
  `wallpaper-backup.txt` from an earlier run is no longer used, so a wallpaper
  changed while the daemon was stopped is not overwritten with an old one.

### Crossfade (FR-1.6)

- New `[general] crossfade_ms` setting (default 400 ms, `0` = hard cut), also
  editable in the GUI Power & Media tab.
- Video-to-video transitions on the native Windows D3D11 presenter blend the
  outgoing frame into the incoming frames; GPU-rendered content (shaders and
  non-native video/image) crossfades in `lwe-render` with a composite shader.
- Still images on Windows are painted by the OS desktop; crossfade for images
  is handled in the M4 section above.

### Playlist and tray (FR-1.5, FR-5.5)

- Per-monitor and `[default]` playlists with `playlist`, `playlist_interval_secs`,
  and `playlist_order` (`sequential`/`shuffle`) in `config.toml`. The daemon
  cycles items after each interval and pauses the cycle with rendering.
- `lwe set` clears the playlist for the target monitor so a single wallpaper
  applies immediately.
- Tray left-click now shows the window; right-click opens the tray menu.

### GUI application (FR-5.6, FR-5.7, P1)

- `lwe-gui` is now a working settings window (FR-5.6) backed by the daemon IPC:
  Library, Monitors, Power & Media, and Status tabs refresh automatically, and
  the GUI starts `lwed` if it is not running. `--minimized` starts in the tray.
- Tray icon (FR-5.5) with Show window, Pause, Resume, Open config, Open config
  folder, and Exit; closing the window hides it to the tray.
- Library tab: native folder picker (`rfd`), add/remove folders, rescan, and a
  128px thumbnail grid. Thumbnails decode through `lwe-media`: PNG/JPEG/WebP
  in-process, videos and AVIF in-process on `video-ffmpeg` builds (the Windows
  release) or through external `ffmpeg` otherwise (placeholder tile when
  unavailable). Click a tile to
  select it and apply it to all monitors or a specific monitor; drag-and-drop a
  file to assign it or a folder to add it to the library. Selected library files
  can be permanently deleted from disk after a confirmation modal; assignments
  pointing at that file are cleared.
- Power & Media tab edits `[general]` and `[media]` and writes `config.toml`
  through `toml_edit`, preserving comments and unknown fields, then sends
  `Reload`. Values are validated before the file is replaced.
- App logo (`assets/lwengine.png`, `assets/lwengine.ico`) is used for the
  window and tray icon, embedded into `lwe-gui.exe`, and used by the Windows
  installer and its shortcuts.
- ADR-0010 documents the GUI stack decision (eframe/egui over Tauri 2).

### Bundled in-process FFmpeg (Windows release, FR-2.1, FR-2.2, FR-5.6)

- `lwe-media` now has a shared `thumbnail` decoder used by `lwe-gui`; videos
  and AVIF produce real thumbnails in-process when the `video-ffmpeg` feature
  is enabled (with a forward seek for representative video frames), and the
  GUI keeps the external `ffmpeg` fallback for default builds.
- AVIF stills decode in-process through `ffmpeg-next` under `video-ffmpeg`
  (preserving alpha and colour range/matrix via a filter graph), so AVIF no
  longer needs an external binary in that build (ADR-0006 addendum).
- `lwe-gui` gained a `video-ffmpeg` feature; `scripts/bundle-dlls.ps1` and
  `scripts/package-windows.ps1` now default to building daemon, CLI, and GUI
  with `video-ffmpeg`, auto-configure MSYS2 FFmpeg paths, and bundle the
  transitive FFmpeg DLLs. The portable ZIP/installer therefore carry video and
  AVIF decode plus GUI thumbnails without an external `ffmpeg.exe`.
- `lwe-cli --features video-ffmpeg` makes `lwe doctor` report the in-process
  decoder instead of warning that `ffmpeg` is missing from `PATH`.
- NFR-6's bundled-FFmpeg installer budget moved from ≤ 45 MB to ≤ 60 MB: the
  MSYS2 FFmpeg codec DLL set is ~187 MB uncompressed, and the Inno Setup
  installer (`lzma2/max`, solid) measures 51.6 MB. The installer script now
  uses the tighter `lzma2/max` compression (54.1 MB → 51.6 MB).

### M3 P0 batch (FR-2.1, FR-2.2, FR-3.3, FR-5.1, FR-5.4, FR-6.1–6.5, FR-7.1)

- **Power rules (FR-6.2–6.4):** `EnvironmentState` is now wired into the render
  loop. `win32` reports fullscreen apps (`SHQueryUserNotificationState`), locked
  sessions (WTS `WTSSessionInfoEx`), display off (`WM_POWERBROADCAST` /
  `GUID_CONSOLE_DISPLAY_STATE`) and battery percent (`GetSystemPowerStatus` on
  battery only). The core policy (`lwe-core::policy::decide`) pauses with reason
  precedence manual > lock > display off > fullscreen > battery; the existing
  policy unit tests cover each rule. Daemon polls the environment every 500 ms
  and logs `rendering state changed paused=... reason=...`.
- **Autostart (FR-6.1):** `lwe autostart on|off|status [--json]` manages the
  per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value
  `LWEngine` pointing at `lwed.exe` next to `lwe.exe`; no admin rights. Linux
  support is deferred to M5 (systemd user unit).
- **`lwe get` (FR-5.1):** new IPC `Command::GetWallpaper` and `Payload::Assignments`
  (protocol 4) resolve assignments with monitor > default > opt-out precedence,
  matching `lwe_core::assignment`. `lwe get [--monitor <id>]` prints effective
  wallpapers and fit.
- **`lwe doctor` (FR-5.4):** now also checks writable config/cache/log
  directories, ffmpeg version, GPU adapter name (from the daemon), compositor
  backend, and attach status. `Status` carries the optional `adapter` field.
- **DPI manifest (FR-3.3):** `lwed.exe` embeds a Per-Monitor V2 awareness
  manifest via `crates/lwe-daemon/build.rs` + `lwed.exe.manifest` (MSVC
  `/MANIFESTINPUT`, GNU `windres` COFF resource; verified `PerMonitorV2` string
  in the GNU release binary). Runtime call remains as fallback.
- **Supervisor (FR-6.5):** render thread runs under `catch_unwind`; an
  unexpected exit is restarted with exponential backoff (250 ms → 2 s, max 5
  failures per 60 s, `lwe-core::supervisor::RestartPolicy` with unit tests).
  After the budget is exhausted the daemon applies a static fallback wallpaper
  (first configured image, otherwise restores the previous desktop wallpaper).
- **AVIF (FR-2.1):** already implemented via `ffmpeg` (ADR-0006) with tests and
  assets; AGENTS known-gaps list corrected. Docs now reflect it as done.
- **HEVC / VP9 (FR-2.2):** added `ffmpeg`-generated decode tests for HEVC in
  MP4 (`libx265`) and VP9 in WebM (`libvpx-vp9`) that skip loudly when the
  encoder is missing. Both pass on the test machine in default and
  `video-ffmpeg` builds.
- **Packaging (FR-7.1):** `scripts/package-windows.ps1` builds a portable ZIP
  and invokes Inno Setup 6 on `packaging/windows/lwengine.iss` (per-user
  `PrivilegesRequired=lowest`, installs under LocalAppData, optional HKCU Run
  autostart). Portable ZIP verified locally; installer EXE not built because
  Inno Setup is not installed on the test machine.
- QA smoke (2026-12-16, Windows 11 AMD iGPU, release build): daemon reports
  `adapter AMD Radeon(TM) Graphics`, `lwe get` resolves monitor/default, pause
  and resume flip `paused`, autostart on/status/off writes and removes the Run
  value. Live fullscreen/lock/display-off/battery transitions not yet exercised.

### Native texture video path (D3D11 decode to presenter)

- Windows video now decodes H.264 on the presenter's own D3D11 device and
  blits the GPU texture straight to the swapchain (ADR-0009): no CPU NV12
  copy, no wgpu device. Measured 2026-12-15, 1080p60, 20 s, one monitor:
  CPU 7.1% of one core (NFR-2 PASS, was 20.1% on the CPU-transfer path),
  private working set median 61.3 MB / peak 119.0 MB (NFR-4 PASS), 0 drops.
- The decode worker (FFmpeg D3D11VA) and the presenter share one D3D11 device.
  Without protection, concurrent immediate/video context calls crashed
  `amdxx64.dll` after a few minutes of looping video. `Win32VideoPresenter`
  now enables `ID3D11Multithread::SetMultithreadProtected(true)` on that
  device, and the texture decoder loops at EOF by seeking the same stream
  back to the start instead of closing and reopening it. Verified with a
  420 s repro run (21 loops, no crash).
- Official 10-minute bench (2026-12-16, 1080p60, one monitor): CPU **6.8%**
  (NFR-2 PASS), private working set median **61.6 MB** / peak **97.4 MB**
  (NFR-4 PASS), **11 drops / 36005 frames** (0.03%, M2 exit criterion PASS),
  startup **385.0 ms** (NFR-5 PASS), verdict **PASS**.
- `gpu_frame_ms` stays `null` on this path (no wgpu timestamp); desktop
  visibility behind icons was confirmed by eye on 2026-12-16
  (`docs/manual-qa.md`).
- Handle leak on wallpaper switch / pause-resume: `D3D11CreateDevice` leaks one
  Thread handle per call on the Windows 11 AMD setup. `Win32VideoPresenter` now
  keeps its D3D11 device alive for the daemon lifetime and releases only
  swapchains/views/processors, so 30 video<->image switch cycles and 5
  pause/resume cycles keep handles flat.
- Added loop seam test `loop_seek_back_has_no_duplicate_or_missing_timestamps`
  with tiny `assets/test/loop-tiny.mp4`, and
  `corrupt_video_is_reported_as_decode_error`; corrupt/truncated video files
  keep the daemon alive with a clear load warning (QA in `docs/manual-qa.md`).
- M2 exit criteria recorded as done. The 4K60 mid-range GPU criterion is
  moved to M4 (`docs/ROADMAP.md`) because the test machine cannot run 4K60; it
  is not verified yet. `docs/quickstart-win.md` now describes the library
  watcher instead of saying it does not exist.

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
  `desktop wallpaper set` (`still.png`) dropped from ~779 ms to ~265.5 ms
  in that earlier single run; a later clean re-measure (5 fresh starts with
  `--config config.idle.toml`, endpoint process start -> first wallpaper
  visible) gave median **351.9 ms** (322.6, 333.8, 351.9, 387.3, 517.2 ms),
  meeting **NFR-5** (≤ 500 ms) on median. See `docs/benchmarks.md`.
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

### Native D3D11 video presenter wired into the daemon (ADR-0009)

- `lwe-platform`: `BackendCapabilities` gains `native_video_presenter`;
  the Win32 backend reports `true`. `Win32VideoPresenter` now calls DXGI
  `Present(1, 0)` after `VideoProcessorBlt` so frames reach the screen.
- `lwe-daemon`: `tick_videos` tries `present_video_nv12` first for CPU NV12
  frames. On success it skips the wgpu upload, recycles the planes, and
  records the first frame for NFR-5. Video spawn and resume skip
  `ensure_gpu_target` and pass no D3D12 device when the backend reports a
  native presenter, so no `wgpu::Device` is created for that path. The
  presenter is released when a video stops, pauses, a monitor is removed,
  surfaces rebuild, and on shutdown.
- `lwe status`: `attached` now also counts monitors with a running native
  video, so `lwe-bench --scenario video` no longer refuses to run.
- Measured on one 1920x1200 monitor, release `video-ffmpeg`,
  `wp-1080p60.mp4`, `lwe-bench --scenario video` 20 s: private working set
  median **91.6 MB** (peak 94.6 MB) on the D3D11 path, against **112.5 MB**
  median (peak 114.4 MB) on the old wgpu shared-texture path in a same-day
  comparison run. Video `startup_ms` was 499.7 ms on the new path against
  1,106.8 ms on the old path. CPU in those 20 s runs was 20.1% (new) and
  16.1% (old) of one core, so both fail NFR-2 in that setup; the new path
  transfers `d3d12va` frames to CPU NV12 because the wgpu D3D12 device is
  intentionally not created. See `docs/benchmarks.md`.
- Crash note from QA: starting the daemon from a PowerShell
  `Start-Process` without `C:\msys64\mingw64\bin` on `PATH` crashed with
  `0xc06d007e` (entry point not found) when in-process FFmpeg loaded its
  delay-load DLLs. Starting foreground, or with that directory on `PATH`,
  works. This is an environment requirement, not a presenter bug.

### Library watcher and cached index wired into the daemon

- The daemon now owns a library bridge thread (`lwe-library`): it starts the
  `lwe-media` watcher (500 ms debounce) over the configured folders and keeps
  `library.json` in the cache dir fresh — rebuilt on start, on
  `lwe library add/remove`, on config reload, and on filesystem changes.
  Watcher failures degrade to manual scans instead of failing startup.
- `lwe library scan` now counts from the same index (`build_index`) and
  saves it, so scan numbers and watcher state cannot disagree. The daemon's
  private walk was removed.
- Live proof (2026-12-15): watcher started over the test folder, index built
  with 3 entries; a new file added while the daemon ran raised it to 4
  without any scan command.

- NFR-1 committed (b64e922).
- NFR-4 private-working-set work committed (c5e4496).
