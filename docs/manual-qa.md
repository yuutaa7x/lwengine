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

## Library watcher (2026-12-15)

- Setup: config tes dengan satu folder library berisi 3 file media (a.png, b.mp4, real.mp4).
- Start daemon: log `library watcher started folders=1`, index `library.json` di cache dir berisi 3 entri.
- Tambah `d.png` saat daemon berjalan (tanpa perintah scan): dalam ~3 detik log `library index rebuilt entries=4` dan index berisi `d.png`.
- `lwe library scan` melaporkan 4 file. Shutdown daemon di sesi ini via taskkill (bukan Ctrl+C), jadi urutan stop bridge belum terbukti live; batas stop ≤200 ms dibuktikan unit test `stop_returns_promptly` di lwe-media.
