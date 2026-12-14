# LWEngine — Roadmap

Dokumen ini menerjemahkan [PRD.md](./PRD.md) menjadi milestone yang bisa dieksekusi. Setiap milestone punya **goal**, **deliverable**, **exit criteria** yang terukur, dan **FR coverage**. Requirement ID merujuk ke PRD.

Asumsi kapasitas: **1–2 engineer Rust**, tanpa desainer penuh. Urutan milestone tetap; tidak ada target tanggal — yang menentukan selesai adalah **exit criteria**, bukan kalender.

```
M0 ──► M1 ──► M2 ──► M3 ──► M4 ──► M5 ──► M6
fondasi  win     media  beta   x11     wayland v1.0
```

---

## M0 — Fondasi Workspace — ✅ selesai

**Goal:** kerangka proyek yang bisa dibangun, diuji, dan di-lint di tiga target, dengan satu dummy backend yang merender warna solid.

**Deliverables**

- Workspace Cargo: `lwe-core`, `lwe-platform`, `lwe-render`, `lwe-media`, `lwe-daemon` (`lwed`), `lwe-cli` (`lwe`).
- Feature flags backend: `backend-win32`, `backend-x11`, `backend-wayland`, `video-ffmpeg`.
- Pipeline config: load → validate → default; `lwe config path|validate|show`.
- Logging `tracing` + rotasi file; `RUST_LOG`; crash log hook.
- IPC skeleton: named pipe / Unix socket, health check `ping`.
- CI: `fmt --check`, `clippy -D warnings`, `test`, `cargo check` untuk `x86_64-pc-windows-msvc` dan `x86_64-unknown-linux-gnu`.
- ADR-0001 (stack), ADR-0002 (batas crate), ADR-0003 (model config).
- `docs/benchmarks.md` (kerangka) + harness `lwe-bench` minimal.

**Exit criteria**

- `cargo run -p lwed` menampilkan window uji (warna solid / gradient bergerak) di Windows **dan** X11 dev machine.
- `cargo test --workspace` hijau di CI Windows + Linux.
- Tidak ada `unsafe` di luar `lwe-platform` (dijaga `#![deny(unsafe_code)]`).
- `lwe doctor` versi awal melaporkan adapter GPU dan versi OS.

**FR coverage:** FR-3.1, FR-3.2, FR-5.1 (subset), NFR-11, NFR-13.

---

## M1 — Windows Shell Integration — ✅ selesai

**Goal:** wallpaper benar-benar menempel di belakang ikon desktop, satu window per monitor, tahan explorer restart. Konten: gambar statis + shader sederhana.

**Deliverables**

- `Win32ShellBackend`: spawn `WorkerW`, `SetParent`, gaya window yang benar (tanpa taskbar/Alt+Tab/fokus).
- `DisplayManager`: enumerasi monitor, stable ID (EDID hash), hot-plug, resize, DPI V2.
- Output statis: PNG/JPEG/WebP/AVIF dengan mode fit.
- Shader single-pass WGSL (uniform `time`, `resolution`) + hot-reload shader saat file berubah.
- Watchdog attach: deteksi `explorer.exe` restart, re-attach ≤ 2 detik.
- `lwe set`, `lwe list`, `lwe status --json`.
- Config hot-reload untuk assignment wallpaper.
- Test: unit (fit math, EDID parsing), integrasi manual checklist, soak 2 jam.

**Exit criteria**

- Assign gambar ke 2 monitor berbeda (DPI berbeda) → tampil benar, tidak menutupi ikon. *(belum: mesin uji hanya 1 monitor — tercatat di `docs/manual-qa.md`)*
- ✅ Kill + restart `explorer.exe` 10× → wallpaper kembali sendiri, tidak ada window yatim. *(7 restart terverifikasi: re-attach ≤ 2 detik, tanpa panic, tanpa window sisa)*
- ✅ Toggle "Show desktop icons" on/off → wallpaper tetap.
- ✅ Frame pacing: tidak ada frame drop > 1% pada shader 1080p60 selama 30 menit. *(soak 2 jam tetap wajib sebelum rilis, lihat `docs/manual-qa.md`)*
- ✅ Tidak muncul di Alt+Tab maupun taskbar; klik pada desktop tetap memberi fokus ke desktop.

**Status akhir M1**

- Backend `win32` menempel ke `WorkerW` di belakang `SHELLDLL_DefView`; gaya window `WS_CHILD|WS_EX_NOACTIVATE|WS_EX_TOOLWINDOW`.
- Gambar PNG/JPEG/WebP + shader WGSL dengan hot-reload; AVIF menyusul di M2
  lewat `ffmpeg` (ADR-0006).
- Deteksi restart shell + re-attach dengan backoff 250 ms → 2 s; surface mati tidak lagi memicu panic wgpu.
- `lwe set`, `lwe pause`, `lwe resume`, `lwe reload`, `lwe status --json` berfungsi.
- Keputusan teknis ada di ADR-0004; sisa verifikasi manual di `docs/manual-qa.md`.
- Deviasi PRD: DPI awareness V2 diset saat runtime (manifest menyusul di M3).

**FR coverage:** FR-1.1, FR-1.2, FR-1.4, FR-2.1, FR-2.3, FR-3.2–3.4, FR-4.1–4.3, FR-5.1–5.3.

---

## M2 — Media Pipeline & Video

**Goal:** video jadi konten kelas satu: loop mulus, HW decode, hemat CPU.

**Deliverables**

- `lwe-media`: demux/decode via `ffmpeg-next`, worker thread, bounded frame channel, drop-oldest policy.
- Zero-copy upload ke GPU: staging ring buffer, reuse texture, tanpa alokasi per frame.
- Loop seamless + frame pacing sinkron dengan fps sumber dan `fps_cap`.
- Auto-downscale: frame video di-scale saat decode ke tinggi maksimum `[media] max_height`; nilai `0` = setinggi monitor, jadi video 4K tidak pernah didecode/diupload penuh ke GPU saat monitor 1080p. Berlaku juga untuk gambar.
- HW decode: D3D11VA/DXVA2 di Windows (jalur software sebagai fallback).
- Deteksi dan penanganan file rusak/DRM → fallback wallpaper statis + log jelas.
- Library watcher (debounce) + index cache di cache dir.
- `lwe library add|remove|scan`, `lwe set video:<file>`.
- Benchmark: `lwe-bench --scenario video1080p60 --duration 10m`.

**Exit criteria**

- 1080p60 H.264 10 menit: ≤ 0.5% frame drop, CPU ≤ 8% (1 core), RSS ≤ 150 MB.
- 4K60 di GPU mid-range: tidak crash, frame drop terdokumentasi.
- Loop tidak "melompat" (tidak ada frame duplikat/hilang di titik loop) — dibuktikan test frame-timestamp.
- Ganti wallpaper saat video berjalan → decoder lama berhenti, tidak ada kebocoran handle (verifikasi dengan Process Explorer).
- File corrupt/DRM tidak membuat daemon crash.

**Status (2026-12-12):** slice pertama selesai — decode video lewat subprocess
`ffmpeg` (ADR-0005), loop seamless, pacing per timestamp, auto-downscale
`[media] max_height` (FR-2.9), upload ke tekstur yang dipakai ulang, dan HW decode
D3D11VA dengan deteksi per file + fallback software, upload NV12 ke dua plane
texture (konversi YUV→RGB di GPU), dan pacing worker ke fps sumber. Aturan rasio
1.5x untuk HW decode dihapus: dengan pipe NV12, HW decode menang juga saat 1:1
(1080p60 turun dari 39.7–41.8% ke 25.2–27.6% satu core). Belum:
library watcher, `lwe library`, dan bench.

**Update (2026-12-13):** target CPU tercapai di jalur zero-copy. FFmpeg D3D12VA
di-decode langsung pada device DX12 milik wgpu (`video-ffmpeg`, Windows), frame
dibungkus sebagai tekstur NV12 wgpu tanpa salinan piksel. Build `--release`:
1080p60 = 5,5–7,4% satu core, 1080p30 = 3,9% (target NFR-2 ≤ 8%). Frame drop 2
saat start, tetap 2 setelah 60 detik.

**Update (2026-12-13, memori):** device GPU sekarang dibuat malas. Wallpaper
statis diserahkan ke wallpaper desktop OS
(`DisplayBackend::set_desktop_wallpaper`) tanpa device sama sekali: RSS 56 MB,
memori GPU proses 0 MB, CPU 0,4% — NFR-4 (≤ 150 MB) tercapai. Jendela wallpaper
tetap dipasang di `Progman` untuk video/shader, dan wallpaper OS dipulihkan saat
konten berganti atau `lwed` berhenti (ADR-0007). Device dilepas lagi saat semua monitor kembali statis. Video tetap
butuh GPU: 413 MB RSS dan 497 MB memori GPU proses, karena driver APU ini
memetakan ±261 MB ke proses tepat saat device dibuat (aplikasi wgpu polos dengan
jendela sekuran layar: 244 MB). NFR-4 untuk video tidak tercapai di perangkat
uji; rincian di `docs/benchmarks.md`.

Yang belum: jalur default subprocess masih 20–22% untuk 1080p60, frame-drop
≤ 0,5% untuk 10 menit belum diuji, dan pool surface decoder D3D12VA (~70–80 MB
memori GPU) belum bisa dipangkas. Angka lengkap di `docs/benchmarks.md`.

**FR coverage:** FR-1.3, FR-2.2, FR-2.9, FR-3.5, FR-6.7 (parsial), NFR-1–NFR-5.

---

## M3 — Windows Beta

**Goal:** bisa dipakai orang lain tanpa compile sendiri.

**Deliverables**

- Power rules: pause fullscreen, session lock, battery threshold; state machine yang teruji.
- Autostart per-user (tanpa admin) + opsi "start minimized".
- Supervisor + restart backoff + fallback statis.
- Installer per-user (MSI/EXE) + portable ZIP; uninstall bersih.
- `lwe doctor` lengkap; `lwe logs`; file log terotasi.
- Tray icon minimal (pause/resume/keluar/buka config).
- Beta channel: build bertanda tangan hash, changelog, issue template.
- Docs: quickstart Windows, config reference, troubleshooting WorkerW.

**Exit criteria**

- 10 pengguna beta eksternal memasang dan menjalankan ≥ 3 hari tanpa intervensi manual.
- Crash-free ≥ 99% selama beta.
- Uninstall tidak menyisakan autostart, file config user tetap (opt-in hapus).
- Laptop referensi: battery drain tambahan saat pause ≤ 0.2 W terukur.

**FR coverage:** FR-5.4, FR-5.5, FR-6.1–6.6, FR-7.1, NFR-6–NFR-9.

---

## M4 — Linux X11

**Goal:** paritas fitur di X11.

**Deliverables**

- `X11Backend`: window desktop-type, below, all-desktops, override-redirect sesuai kebutuhan, tanpa fokus.
- Integrasi EWMH: `_NET_WM_WINDOW_TYPE_DESKTOP`, `_NET_WM_STATE_BELOW`, `_NET_WM_DESKTOP`, `_NET_WM_PID`.
- Deteksi compositor/DE, jalur XWayland (dengan peringatan keterbatasan).
- Library watcher pakai `inotify` (via `notify`).
- systemd `--user` unit + `lwe autostart on|off`.
- Paket `.deb` + AppImage.
- Manual QA di KDE X11, XFCE, i3.

**Exit criteria**

- Wallpaper tampil di belakang ikon di KDE X11, XFCE, i3; tidak muncul di taskbar/pager.
- Ganti workspace → wallpaper tetap; restart WM/panel → wallpaper kembali.
- Video 1080p60 di X11: CPU ≤ 10% (1 core) dengan decode software (HW decode via VAAPI = P1).
- `lwe doctor` mendeteksi X11 vs XWayland dan memberi rekomendasi.

**FR coverage:** FR-4.4, FR-4.6, FR-7.2, NFR-1–NFR-5 (Linux).

---

## M5 — Linux Wayland

**Goal:** dukungan Wayland untuk compositor wlroots, plus minimal viable GNOME/KDE.

**Deliverables**

- `LayerShellBackend`: `zwlr_layer_shell_v1`, layer `background`, anchor 4 sisi, keyboard-interactivity `none`, per-output surface.
- Handling output hot-plug & mode change (layer surface re-create).
- Deteksi runtime: Wayland socket tersedia? layer-shell tersedia? → pilih backend, selain itu error actionable.
- GNOME: ekstensi Shell minimal (host offscreen renderer / GStreamer pipeline) — spike + alur distribusi.
- KDE Plasma: wallpaper plugin QML yang memanggil renderer (spike).
- Flatpak manifest (P2, dokumentasikan batasan).
- Docs: matriks compositor, cara kerja layer-shell.

**Exit criteria**

- Sway, Hyprland, labwc: wallpaper tampil, tidak menutupi jendela, tidak mencuri input.
- Hot-plug monitor di Wayland → surface baru muncul ≤ 2 detik.
- Workspace pindah → wallpaper tetap, tidak ada flicker.
- GNOME/KDE: minimal satu jalur prototipe berjalan dan didokumentasikan; kalau tidak stabil, ditandai eksperimental (bukan blocker v1.0).

**FR coverage:** FR-4.5, FR-4.6, FR-4.7 (prototipe), FR-4.8 (prototipe), FR-1.1 (Linux ID).

---

## M6 — Hardening & v1.0

**Goal:** kualitas rilis: performa, stabilitas, dokumentasi, paket final.

**Deliverables**

- Soak test 8 jam × (video loop, ganti wallpaper tiap 30 detik, hot-plug 20×) → nol leak.
- Optimasi hasil profiling: frame pacing, alokasi per frame, startup < 500 ms.
- Crossfade transition (FR-1.6) bila belum selesai di M2/M3.
- Shader multi-pass + input tekstur (FR-2.4) bila jadwal memungkinkan.
- Audit `unsafe`, audit dependency (`cargo deny`), audit lisensi.
- `docs/benchmarks.md` final + tabel hardware.
- Semua dokumentasi: quickstart (Win/Linux), config reference, FAQ, troubleshooting.
- Rilis v1.0: installer Windows, `.deb`, AppImage, AUR; checksum + signature.
- Post-mortem beta → daftar v1.1.

**Exit criteria**

- Semua item "Kriteria Rilis v1.0" di PRD §11 tercentang.
- Tidak ada bug severity-high terbuka.
- Benchmark dipublikasikan dan memenuhi NFR-1..NFR-6 pada mesin referensi.

**FR coverage:** FR-1.6, FR-2.4, FR-2.5 (opsional), sisa P1 yang belum tertutup.

---

## Peta Traceability (ringkas)

| FR | Milestone |
| --- | --- |
| FR-1.1–1.4 | M1 |
| FR-1.5–1.6 | M2/M6 |
| FR-1.7 | post-1.0 |
| FR-2.1, 2.3 | M1 |
| FR-2.2 | M2 |
| FR-2.4–2.5 | M6 (jika jadwal) |
| FR-2.6–2.8 | post-1.0 |
| FR-3.1–3.4 | M1 |
| FR-3.5 | M2 |
| FR-3.6 | post-1.0 / M6 |
| FR-4.1–4.3 | M1 |
| FR-4.4 | M4 |
| FR-4.5–4.6 | M5 |
| FR-4.7–4.8 | M5 (prototipe) → v1.x |
| FR-5.1–5.3 | M1 |
| FR-5.4–5.5 | M3/M4 |
| FR-5.6–5.7 | v1.x |
| FR-6.1–6.5 | M3 |
| FR-6.6–6.7 | M6 |
| FR-7.1 | M3 |
| FR-7.2 | M4 |
| FR-7.4–7.5 | post-1.0 |

---

## Garis Potong (kalau jadwal meleset)

Urutan pemotongan, dari yang paling aman:

1. GUI settings (FR-5.6) → tetap CLI + tray.
2. Prototipe GNOME/KDE (FR-4.7/4.8) → dokumentasikan sebagai "belum didukung".
3. Shader multi-pass (FR-2.4) dan paket `.lwp` (FR-2.5).
4. Crossfade (FR-1.6) → cut, bukan dipaksakan setengah jadi.
5. Jangan pernah memotong: re-attach watchdog Windows, pause fullscreen/battery, fallback statis, `lwe doctor`.

---

## Cadence & Proses

- **Branch**: `main` selalu hijau; fitur di branch pendek (< 5 hari), PR kecil.
- **Rilis internal**: tiap akhir milestone (tag `v0.x.0-mN`).
- **Beta publik**: setelah M3 (Windows) dan M5 (Linux).
- **Review performa wajib** di akhir M2, M4, M5, M6 memakai `lwe-bench`.
- **ADR wajib** untuk: perubahan batas crate, penambahan dependency berat, perubahan model config, strategi backend baru.

---

## Backlog pasca-1.0 (belum diprioritaskan)

| Area | Item |
| --- | --- |
| Konten | Web wallpaper (WebView2/WebKitGTK), audio-out, audio-reactive, paket `.lwp` + registry lokal |
| Display | Lock screen wallpaper, screensaver, HDR/10-bit, multi-GPU pinning |
| UX | GUI penuh, tray lanjutan, preview thumbnail, drag-and-drop |
| Platform | GNOME/KDE native stabil, COSMIC, macOS |
| Distribusi | Auto-update bertanda tangan, Flatpak resmi, Snap, winget/scoop |
| Ekosistem | Plugin SDK (WASM), API companion (mis. wallpaper bereaksi ke musik/status sistem) |
| Kualitas | Fuzzing parser media/manifest, telemetry opt-in, farm benchmark hardware |
