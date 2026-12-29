## WacOS live backdrop and frame tap (2026-12-18)

- **Unit coverage:** `lwe-platform` tests verify the tap header is 32 bytes
  with `seq` at offset 24 and that the two slot names are distinct session-local
  names. `cargo test --workspace` covers these in the standard run.
- **Named handles / double buffer:** manual check still needed with WacOS
  running on Windows: start `lwed` with a shader or video wallpaper, confirm
  WacOS glass panels show the moving wallpaper, and confirm closing `lwed`
  returns WacOS to the static Windows wallpaper within the stale timeout.
- **Fullscreen policy:** with WacOS as the active foreground desktop, `lwed`
  must not report `QUNS_BUSY` fullscreen pause; a real fullscreen app or game
  must still pause playback. Needs a human at the desktop to confirm both
  cases.

### Stop rendering when it's paused (NFR-2 + NFR-4)

- **What was happening**: Pausing a video daemon kept uploading frames through the GPU
  queue without ever presenting them. Each upload held a staging copy of the frame,
  so working set climbed ~90 MB / second until it reached the page file and the SSD
  light turned on.
- **Proof (R/M platform verification)**: pause the daemon while video plays and read the
  RSS track — it must stay flat, and IO Write Bytes/sec must stay at 0 (it currently is).
  No console or logging added to the CLI; the bench GUID-test for paused state is still
  manual until the in-process HW decode path is verified.
- **Suggested initial check**: start video, let it run for a few seconds, then `lwe pause`.
  Read the RSS track over ~3 minutes — flat is the requirement, growing is the bug.
- **Looper / non-MSU Q check**: the same pause pattern must work after a shell restart and
  after a config reload. The re-attach path re-adopts the video, not a still image.
- **If disk touches less than user ventilation codepath**: the daemon bytes/sec is coming
  from the ffmpeg pipe, not from the random-writes. If the man page shows I/O, expose
  the actual compare with IO Read Bytes/sec + page-file reads. If that's the same, TWIRL the
  note and keep the to-do for video re-test after the HW decode path is added.

### Native texture video path: visible behind desktop icons (2026-12-15)

- Machine: one monitor 1920x1200, Windows 11, AMD iGPU. Bench 20 s PASS
  (CPU 7.1% of one core, private median 61.3 MB, 0 drops), but screenshots
  were covered by app windows. Confirm by eye: run a video wallpaper, minimize
  all windows, check the moving picture shows behind the desktop icons.
  Restore the old wallpaper afterwards and verify with GET.
- 2026-12-16: official 10-minute bench PASS (CPU 6.8%, private median 61.6 MB /
  peak 97.4 MB, 11 drops / 36005 frames = 0.03%, startup 385.0 ms). The loop
  crash (`0xC0000005` in `amdxx64.dll`) is fixed by D3D11 multithread
  protection on the shared device; a 420 s repro (21 loops) and the 10-minute
  run both stayed alive with no `crash.log`. 2026-12-16, later: the desktop
  visibility check was confirmed by eye — the user ran the video wallpaper,
  minimized all windows, and saw the moving video behind the desktop icons
  (single monitor 1920x1200, Windows 11, AMD iGPU). That daemon session ran
  1578 s (~26 min) without crash, 2 drops; stopped with taskkill /F and the
  wallpaper was restored to `still.png` (GET matched).

### M2 exit criteria checks (2026-12-16)

- **Loop seam (no duplicate/missing frame at loop point)**: automated test
  `loop_seek_back_has_no_duplicate_or_missing_timestamps` in `lwe-media`
  (feature `video-ffmpeg`) decodes `assets/test/loop-tiny.mp4` (96x64, 30
  frames @30fps), calls the same `rewind_stream` seek-back used by the texture
  loop, and decodes again. Both passes deliver 30 frames, the second pass
  timestamps equal the first, the interval is constant with no gap or repeat,
  and the last frame to first frame seam has no duplicate. 4K60 on a mid-range
  GPU was skipped by user decision (test machine not strong enough).
- **Wallpaper switch while video runs + pause/resume (handle check)**: 30
  video<->image switch cycles and 5 pause/resume cycles on the Windows 11 AMD
  iGPU machine. Old decoder stops (worker thread leaves the process). A slow
  handle leak was found and fixed: `D3D11CreateDevice` leaks one Thread handle
  per call on this setup (reproduced outside the daemon with a 50-iteration
  create/release loop, 1 handle per call). The presenter used to recreate the
  D3D11 device on every pause/resume or wallpaper switch, so handles grew by
  one per cycle. `Win32VideoPresenter` now keeps the D3D11 device alive for
  the daemon lifetime and only releases swapchains/views/processors. After the
  fix, handles stay flat across 30 video<->image cycles (1633-1643 handles at
  still/video states, no growth; threads 37-41) and across 5 pause/resume
  cycles (1663/1673), logs have no warn/error/panic, and an idle still
  wallpaper settles to ~54 MB private working set.
- **Corrupt file**: `corrupt-garbage.mp4` (random bytes) and
  `corrupt-truncated.mp4` (first 4 KB of a real clip) set as wallpaper. The
  daemon stayed alive, logged `wallpaper failed to load ... decode failed:
  opening ...` (FFmpeg error), `attached` stayed 0 while broken, then a valid
  video applied and attached again. Unit test
  `corrupt_video_is_reported_as_decode_error` covers the typed decode error.

## M3 P0 checks (2026-12-16)

- **Smoke (Windows 11 AMD iGPU, release `video-ffmpeg`):** daemon running with
  a static default wallpaper; `lwe status` reports adapter
  `AMD Radeon(TM) Graphics`, backend `win32`; `lwe get` shows monitor and
  default entries; `lwe pause` / `lwe resume` flip `paused`; `lwe doctor` passes
  config, logs, permissions, ffmpeg, daemon, adapter, compositor (attach warns
  for static images because they use the OS desktop API and report 0 surfaces).
- **Autostart:** `lwe autostart on` wrote
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LWEngine` with the
  quoted `lwed.exe` path; `status --json` reported it enabled; `off` removed it
  and status returned disabled. Verified on the test machine; powered by
  `reg.exe`, no admin.
- **Power rules (FR-6.2–6.4):** the state machine is unit-tested. Live checks
  still needed on a laptop/desktop: start a video or shader, open a borderless
  fullscreen app (pause reason `fullscreen` in the log), lock the session
  (`session_locked`), turn the display off (`display_off`), and unplug the
  charger below the battery threshold (`battery`). Verify playback resumes when
  the condition clears. Config switches: `[general] pause_on_fullscreen` and
  `pause_on_battery_below` (0 disables).
- **Supervisor (FR-6.5):** `RestartPolicy` unit tests cover backoff doubling,
  the 5-per-minute budget, window recovery, and reset after a long run. A forced
  renderer crash has not yet been reproduced live; simulate by killing the
  render path only if a debug hook is added.
- **DPI manifest (FR-3.3):** `PerMonitorV2` string is present in
  `target\release\lwed.exe` (GNU build, `windres` resource). Mixed-DPI visual
  check still waits for a multi-monitor machine.
- **HEVC/VP9 (FR-2.2):** `lwe-media` tests generate 64x48 clips with
  `libx265` (MP4) and `libvpx-vp9` (WebM) and decode the first frame; both pass
  in default and `video-ffmpeg` builds. Not yet played on the desktop itself.
- **Portable ZIP / installer (FR-7.1):** `scripts/package-windows.ps1` produces
  both `target\package\LWEngine-<version>-windows-x64-portable.zip` and, with
  Inno Setup 6 (`ISCC.exe`), the per-user installer EXE from `dist\`.
- **Bundled FFmpeg release (2026-12-16, Windows 11, AMD iGPU):**
  `scripts/package-windows.ps1` with the default `video-ffmpeg` feature built
  all three exes and bundled 113 MSYS2 DLLs (`dist\` 187 MB; installer 51.6 MB
  with `lzma2/max`, portable ZIP 72.2 MB). Running `dist\lwed.exe --config
  <video config>` with `PATH=C:\Windows\System32;C:\Windows` (no
  `ffmpeg.exe`/`ffprobe.exe`) decoded and rendered `loop-tiny.mp4`; the process
  loaded `avcodec-63.dll`, `avformat-63.dll`, `avutil-61.dll`, and
  `swscale-10.dll` from `dist\`, and `dist\lwe.exe doctor` reported `ffmpeg:
  in-process decoder (bundled FFmpeg libraries)`. The same check with
  `dist\lwe-gui.exe` (sanitized `PATH`) kept the GUI alive and loaded the same
  FFmpeg DLLs into both `lwe-gui.exe` and its auto-started `lwed.exe` while the
  library grid decoded video thumbnails.

## M4 hardening (2026-12-17)

- **Content package `.lwe` (FR-2.5):** built `demo-shader.lwe` (shader + extra
  asset) and `demo-image.lwe` (still image) zips; `lwe set package:<file> --all`
  loaded both in a live daemon (shader rendered, image handed to the OS).
- **Image crossfade (FR-1.6):** live daemon log with `crossfade_ms = 1000`
  showed GPU device creation, `crossfade queued for the next content`, and
  GPU release after the fade for image→shader, shader→image, and image→image
  transitions. Visual smoothness still needs a human eye at the desktop;
  image↔native video remains a hard cut.
- **Dependency audit:** `cargo deny check` passes (`advisories`, `bans`,
  `licenses`, `sources`); `zip` was moved from 2.6.1 to 9.x because of the
  advisories in 2.x.

## M3 beta packaging and docs (2026-12-17)

- **Installer + portable ZIP (FR-7.1):** `scripts/package-windows.ps1` built
  `target\package\LWEngine-0.1.0-windows-x64-portable.zip` (75.6 MB) and
  `LWEngine-0.1.0-windows-x64-setup.exe` (54.1 MB) with Inno Setup 6, plus
  `SHA256SUMS.txt`. Silent install to a temp dir (`/VERYSILENT /TASKS=autostart`)
  installed 119 entries (including `lwe-gui.exe` and `CHANGELOG.md`) and wrote
  the Run value `"...\lwe-gui.exe" --minimized`. Silent uninstall removed the
  install dir, the Run value, and the uninstall registry key; the user config
  at `%APPDATA%\LWEngine\config.toml` stayed. No admin/UAC was needed.
- **Autostart (FR-6.1):** `lwe autostart on` now prefers
  `"...\lwe-gui.exe" --minimized` when the GUI sits next to `lwe.exe`, and
  falls back to `lwed.exe`. Verified with `dist\lwe.exe autostart on|status|off`
  (Run value written and removed).
- **Beta channel:** `.github/ISSUE_TEMPLATE/` has bug report and feature request
  forms; package artifacts include `CHANGELOG.md` and `SHA256SUMS.txt`.
- **Docs:** `docs/config-reference.md` added; WorkerW troubleshooting updated in
  `docs/quickstart-win.md`.
- **Still manual (needs a human at the desktop):** tray left/right click and
  menu actions, native folder picker, OS drag-and-drop of files/folders, and
  live power rules (fullscreen pause, session lock, display off, battery
  threshold). Record results here when checked.

## GUI Fluent + tray (2026-12-17)

- **Tray saat window tersembunyi (FR-5.5):** Windows 11, satu monitor, config
  sementara (`%TEMP%\opencode\lwe-fluent-smoke\config.toml`), build debug
  `lwed` + `lwe-gui`. `WM_CLOSE` menyembunyikan window (`IsWindowVisible=false`,
  proses tetap hidup). Perintah menu tray disimulasikan lewat pesan Win32 ke
  window tray milik proses: Show window (1000) menampilkan window lagi, Pause
  wallpaper (1002) membuat `lwe status --json` melaporkan `paused: true` tanpa
  menampilkan window, Resume wallpaper (1003) mengembalikan `paused: false`
  tanpa menampilkan window, Open config (1004) membuka `config.toml` di
  Notepad, Open config folder (1005) membuka folder config di Explorer, dan
  Exit (1006) mengakhiri `lwe-gui` serta menghapus window tray-nya. Klik kiri
  dan klik ganda tray (callback message tray) menampilkan window yang
  tersembunyi, termasuk saat start dengan `lwe-gui --minimized`.
- **Masih manual (perlu manusia):** klik kanan menu tray dengan mouse asli,
  kehalusan animasi sidebar/page secara visual, cek tema terang/gelap/accent
  di Windows 11 bersih, native folder picker, dan OS drag-and-drop.

## Library duplicates, compress & resize, updates (belum diverifikasi)

- **Duplikat:** folder berisi klip yang sama dalam dua resolusi (misalnya
  `clip.mp4` 4K dan `clip-1080p.mp4`) serta varian `ezgif.com-video-speed`.
  Pastikan section **Duplicate videos** muncul, resolusi kecil di atas dan
  resolusi besar di bawah, dan tile utama menampilkan `VIDEO WxH`.
- **Compress & resize:** pilih satu video, panel kanan muncul dari kanan.
  Isi Width/Height bebas, coba checkbox **Maintain aspect ratio**, klik
  **Compress & resize**. Pastikan file baru `<nama>-WxH.mp4` muncul tanpa
  menimpa file asli, hasilnya memenuhi frame tanpa black bar (crop tengah bila
  aspek beda, mis. 16:9 -> 16:10), dan library ter-rescan otomatis.
  Memerlukan `ffmpeg` dengan encoder `libx264` di PATH atau `LWE_FFMPEG`.
  Cek juga popup **Apply…** (fit + target semua/satu monitor), panel kanan
  hanya muncul saat wallpaper dipilih, halaman **Settings**, dan tombol
  Refresh/Pause sejajar di sidebar.
- **Update opt-in:** dengan `[updates] enabled = false` tidak ada request
  jaringan saat GUI dibuka. Tombol **Check now** di Power & Media menampilkan
  rilis terbaru; **Download & install** memverifikasi `SHA256SUMS.txt` lalu
  menjalankan installer silent. Cek juga push ke `main` setelah CI lulus
  otomatis membuat tag patch berikutnya (mis. `v0.9.57`) dan publish release
  berisi `LWEngine-<versi-tag>-windows-x64-setup.exe` + `SHA256SUMS.txt`;
  push tag `v*` manual memakai tag itu apa adanya. `lwe-gui` menampilkan versi
  tag yang sama.

## Library watcher (2026-12-15)

- Setup: config tes dengan satu folder library berisi 3 file media (a.png, b.mp4, real.mp4).
- Start daemon: log `library watcher started folders=1`, index `library.json` di cache dir berisi 3 entri.
- Tambah `d.png` saat daemon berjalan (tanpa perintah scan): dalam ~3 detik log `library index rebuilt entries=4` dan index berisi `d.png`.
- `lwe library scan` melaporkan 4 file. Shutdown daemon di sesi ini via taskkill (bukan Ctrl+C), jadi urutan stop bridge belum terbukti live; batas stop ≤200 ms dibuktikan unit test `stop_returns_promptly` di lwe-media.
