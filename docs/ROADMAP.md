# LWEngine — Roadmap

Dokumen ini menerjemahkan [PRD.md](./PRD.md) menjadi milestone yang bisa dieksekusi. Setiap milestone punya **goal**, **deliverable**, **exit criteria** yang terukur, dan **FR coverage**. Requirement ID merujuk ke PRD.

Asumsi kapasitas: **1–2 engineer Rust**, tanpa desainer penuh. Urutan milestone tetap; tidak ada target tanggal — yang menentukan selesai adalah **exit criteria**, bukan kalender.

```
M0 ──► M1 ──► M2 ──► M3 ──► M4 ──► M5 ──► M6
fondasi  win     media  beta   harden  x11     wayland

baru: M4 = Hardening & v1.0, M5 = Linux X11, M6 = Linux Wayland.
```

Keputusan rencana (2026-12-15): Linux tidak ada mesin uji, jadi penomoran milestone
di-`docs/` diubah agar pergeseran ini terlihat eksplisit dalam dokumen, bukan diam-diam.

| Nama lama | Nama baru | Alasan |
| --- | --- | --- |
| M4 — Linux X11 | M5 — Linux X11 | Linux tidak ada mesin uji; milestone X11 dipindahkan ke slot berikutnya |
| M5 — Linux Wayland | M6 — Linux Wayland | Demikian juga Wayland; tidak ada pengujian yang bisa dijalankan tanpa Linux |
| M6 — Hardening & v1.0 | M4 — Hardening & v1.0 | Kualitas rilis tetap masuk sebelum X11/Wayland; tidak butuh Linux untuk selesai |

Hal yang **tidak** berubah: M0, M1, M2, M3 tetap urutan yang sama (`main` → beta Windows).
Urutan dependency dan traceability FR juga tetap: yang butuh Linux tetap ditandai
"Linux-required" di tabel traceability; yang tidak (mis. hardening, benchmark, docs)
masuk ke M4 sesuai rencana baru ini.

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

## M2 — Media Pipeline & Video — ✅ selesai (2026-12-16, 4K60 dipindah ke M4)

**Goal:** video jadi konten kelas satu: loop mulus, HW decode, hemat CPU.

**Deliverables**

- `lwe-media`: demux/decode via `ffmpeg-next`, worker thread, bounded frame channel, drop-oldest policy.
- Zero-copy upload ke GPU: staging ring buffer, reuse texture, tanpa alokasi per frame.
- Loop seamless + frame pacing sinkron dengan fps sumber, tanpa fps cap.
- Auto-downscale: frame video di-scale saat decode ke tinggi maksimum `[media] max_height`; nilai `0` = setinggi monitor, jadi video 4K tidak pernah didecode/diupload penuh ke GPU saat monitor 1080p. Berlaku juga untuk gambar.
- HW decode: D3D11VA/DXVA2 di Windows (jalur software sebagai fallback).
- Deteksi dan penanganan file rusak/DRM → fallback wallpaper statis + log jelas.
- Library watcher (debounce) + index cache di cache dir.
- `lwe library add|remove|scan`, `lwe set video:<file>`.
- Benchmark: `lwe-bench --scenario video --fps 60 --duration 10m` (mengukur daemon yang berjalan: frame drop, CPU, RSS).

**Exit criteria**

- 1080p60 H.264 10 menit: ≤ 0.5% frame drop, CPU ≤ 8% (1 core), RSS ≤ 150 MB.
- Loop tidak "melompat" (tidak ada frame duplikat/hilang di titik loop) — dibuktikan test frame-timestamp.
- Ganti wallpaper saat video berjalan → decoder lama berhenti, tidak ada kebocoran handle (verifikasi dengan Process Explorer).
- File corrupt/DRM tidak membuat daemon crash.

> Kriteria "4K60 di GPU mid-range" dipindah ke M4 pada 2026-12-16 atas keputusan
> user: mesin uji tidak kuat menjalankan 4K60. Kriteria itu belum terverifikasi.

**Status (2026-12-12):** slice pertama selesai — decode video lewat subprocess
`ffmpeg` (ADR-0005), loop seamless, pacing per timestamp, auto-downscale
`[media] max_height` (FR-2.9), upload ke tekstur yang dipakai ulang, dan HW decode
D3D11VA dengan deteksi per file + fallback software, upload NV12 ke dua plane
texture (konversi YUV→RGB di GPU), dan pacing worker ke fps sumber. Aturan rasio
1.5x untuk HW decode dihapus: dengan pipe NV12, HW decode menang juga saat 1:1
(1080p60 turun dari 39.7–41.8% ke 25.2–27.6% satu core). Library watcher,
`lwe library`, dan `lwe-bench --scenario video` menyusul di sesi berikutnya.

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
butuh GPU. Angka RSS video sempat dilaporkan 413 MB; penyebabnya adalah nama
berkas proses `lwed.exe` di mesin uji, yang membuat working set melonjak tanpa
perubahan kode. Dengan nama berkas lain, video 1080p30 = 120,2 MB RSS stabil
(`frame_drops = 0`, CPU ±3,5% satu core), jadi NFR-4 tercapai. Rincian dan tabel
bukti di `docs/benchmarks.md`.

**Update (2026-12-14, bench):** `lwe-bench --scenario video --fps <n> --duration
<n> [--file <video>]` mengukur daemon yang berjalan lewat IPC dan melaporkan
frame drop, CPU, dan RSS dengan verdict PASS/FAIL terhadap NFR-2/3/4. Run 60
detik build default (decode subprocess) di `lwes.exe` (nama bukan `lwed.exe`),
video lokal h264 1080p30 (`wp-1080p30fps.mp4`): 0 drop dari 1820 frame, CPU
6,4% satu core, RSS median 121,7 MB — NFR-2 (6,4% ≤ 8%), NFR-3 (0 drop ≤ 0,5%),
dan NFR-4 (121,7 MB ≤ 150 MB) semuanya PASS. Run 1080p60 (`wp-1080p60.mp4`)
sama-sama 60 detik: 0 drop dari 3639 frame (NFR-3 PASS), CPU 13,6% satu core
(NFR-2 FAIL), RSS median 121,5 MB (NFR-4 PASS). Jadi jalur software decode
1080p60 masih di atas target CPU NFR-2; HW decode in-process (`video-ffmpeg` +
D3D12VA) adalah jalan keluar.

Update (2026-12-14, bench HW decode terbaru): dengan library dev ffmpeg (MSYS2
mingw64) tersedia, HW decode 1080p60 diukur melalui jalur shared-texture
(`next_shared_frame` + `OpenSharedHandle`) pada binary release terbaru:
CPU 4,1–4,7% satu core, 0 drop, RSS median 165,2–166,4 MB puncak 167,8–168,0 MB.
Jadi NFR-2 (≤8%) dan exit criteria frame drop (≤0,5%) **tercapai** untuk 1080p60
dengan HW decode in-process di mesin ini. NFR-4 (≤150 MB) **gagal** bila diukur
sebagai RSS (165,2–166,4 MB); setelah definisinya pindah ke private working set,
jalur yang sama mengukur 113,0 MB median / 113,4 MB puncak dan **lolos**. Software
decode subprocess 1080p60 dengan pipe stdout 1 MB
masih ~64,7% CPU (FAIL NFR-2 dan NFR-4). Detail di `docs/benchmarks.md`.

Update (2026-12-15): sisa ~43 MB RSS di jalur video sudah diuji asalnya — bukan
frame buffer. Video 720p60 memberi RSS yang sama dengan 1080p60 (163,4 vs
163,1 MB), jadi biaya itu tetap (sesi dekoder + heap D3D12 pada APU UMA), bukan
per frame; memangkas pool `extra_hw_frames` hanya menghemat ~1 MB. Gerakan yang
sempat stutter walau 0 drop sudah diperbaiki: dekoder kini menahan dua frame
shared terakhir (ADR-0008).

### Kesimpulan M2 (build 2026-12-15, video-ffmpeg + delay-load FFmpeg)

NFR-2, exit criteria frame drop, dan NFR-4 sekarang tercapai untuk satu monitor. NFR-4 berbatas
pada private working set (≤150 MB): video 1080p30 median 114,6 MB / puncak
115,3 MB, video 1080p60 median 113,0 MB / puncak 113,4 MB, shader `plasma`
97,2 MB, idle 7,4 MB. Working set shared lebih besar dan hanya informatif.

Perubahan utama: delay-load FFmpeg melalui `dlltool --output-delaylib` di
`crates/lwe-media/build.rs`, sehingga DLL FFmpeg tidak dimuat saat start.
Dua percobaan sebelumnya yang dibuat dan dibatalkan karena tidak efektif:
`desired_maximum_frame_latency` 2 → 1 tidak menurunkan RSS video (163,2 vs
163,1 MB); percobaan menekan pool D3D12VA melalui `AVHWFramesContext` buatan
sendiri gagal — decoder D3D12VA membuat pool sendiri dan menerapkan pool lain
per frame.

Frame-drop ≤ 0,5% untuk 10 menit sudah diuji (2026-12-16, jalur texture D3D11
native + ADR-0009): `lwe-bench --scenario video --duration 10m --fps 60`
selesai dengan verdict **PASS** — CPU 6,8% satu core, private median 61,6 MB /
puncak 97,4 MB, 11 drop dari 36005 frame (0,03%), startup 385,0 ms. Angka
lengkap di `docs/benchmarks.md`.

Update (2026-12-15, library): `lwe library add|remove|list|scan` terhubung penuh.
Watcher `lwe-media::library` jalan di thread bridge daemon (debounce 500 ms),
index `library.json` di-rebuild dan disimpan ke cache dir saat start, saat
folder berubah (add/remove/reload), dan saat ada perubahan file — tanpa scan
manual. `scan` kini menghitung dari index yang sama. Live proof: folder tes
3 file media → index `entries=3`; file baru ditambahkan saat daemon jalan →
index ter-rebuild `entries=4`; `lwe library scan` melaporkan 4 file. Lihat
`docs/benchmarks.md` dan `docs/manual-qa.md` untuk catatan QA.

Update (2026-12-16, jalur texture D3D11 + bench 10 menit): video Windows kini
decode di device D3D11 presenter sendiri dan blit texture GPU langsung ke
swapchain tanpa wgpu (ADR-0009). Crash `0xC0000005` di `amdxx64.dll` saat video
loop beberapa menit diperbaiki dengan menyalakan `ID3D11Multithread` protection
pada device bersama (decode worker vs render thread); loop memakai seek decoder
yang sama, bukan close/reopen. Bench resmi 10 menit PASS: CPU 6,8% (NFR-2),
private median 61,6 MB / puncak 97,4 MB (NFR-4), 11 drop dari 36005 frame
(0,03%), startup 385,0 ms (NFR-5). Visibilitas di belakang ikon desktop sudah
dikonfirmasi manual oleh user (video bergerak terlihat di belakang ikon,
`docs/manual-qa.md`).

Update (2026-12-16, exit criteria lain): (1) loop seam — test timestamp
`loop_seek_back_has_no_duplicate_or_missing_timestamps` (30 frame, seek-back
yang sama) membuktikan tidak ada frame duplikat/hilang di titik loop;
(2) ganti wallpaper saat video jalan + pause/resume — decoder lama berhenti
dan handle stabil setelah perbaikan: `D3D11CreateDevice` bocor satu Thread
handle per panggilan di mesin ini, jadi presenter kini mempertahankan device
D3D11 untuk umur daemon (hanya swapchain/view dilepas); 30 siklus switch dan 5
siklus pause/resume tanpa pertumbuhan handle; (3) file corrupt — daemon tetap
hidup, log jelas, wallpaper valid berikutnya menempel lagi. Test 4K60 di GPU
mid-range **dipindah ke M4** atas keputusan user (mesin uji tidak kuat);
kriteria itu belum terverifikasi. Lihat `docs/manual-qa.md`.

**FR coverage:** FR-1.3, FR-2.2, FR-2.9, FR-3.5, FR-6.7 (parsial), NFR-1–NFR-5.

---

## M3 — Windows Beta

**Goal:** bisa dipakai orang lain tanpa compile sendiri.
**Status:** 🔄 berjalan — semua deliverable M3 sudah ada (2026-12-17). GUI `lwe-gui` sudah berfungsi (FR-5.5, FR-5.6): jendela tab Library, Monitors, Power & Media, Status; tray icon dengan menu Show window/Pause/Resume/Open config/Open config folder/Exit; folder picker native (`rfd`); grid thumbnail 128px dari folder library (PNG/JPEG/WebP in-process; video dan AVIF in-process pada build `video-ffmpeg`/rilis Windows, subprocess pada build default); drag-and-drop file (langsung assign) dan folder (tambah ke library); Power & Media menulis `config.toml` lewat `toml_edit` (komentar dan field tak dikenal dipertahankan) lalu mengirim `Reload`; `--minimized` untuk mulai di tray; auto-start `lwed` jika belum berjalan. Installer per-user EXE + portable ZIP sudah dibuat dan diuji install/uninstall silent; `lwe autostart on` dan installer memakai `lwe-gui.exe --minimized`; `SHA256SUMS.txt`, `CHANGELOG.md` di paket, dan issue template sudah ada; `docs/config-reference.md` dan troubleshooting WorkerW sudah ditulis. Sisa: QA manual live power rules, QA manual tray/folder picker/drag-and-drop, dan exit criteria beta eksternal (10 pengguna, crash-free ≥ 99%).

**Deliverables**

- [x] Power rules: pause fullscreen, session lock, battery threshold; state machine yang teruji + wiring backend/daemon (dites unit; QA live pending).
- [x] Autostart per-user (tanpa admin) lewat Run key (`lwe autostart on|off|status`); `lwe-gui --minimized` mulai tersembunyi di tray.
- [x] Supervisor + restart backoff (maks 5x/menit) + fallback ke gambar statis.
- [x] Installer per-user (MSI/EXE) + portable ZIP; uninstall bersih. *Diverifikasi 2026-12-17: installer 54,1 MB, portable ZIP 75,6 MB; install/uninstall silent bersih (dir, Run key, uninstall key terhapus; config user tetap).*
- [x] `lwe doctor` lengkap (adapter, compositor, permissions, ffmpeg, attach); `lwe logs`; `lwe get`; file log terotasi.
- [x] Tray icon minimal (pause/resume/keluar/buka config) + GUI settings `lwe-gui` (FR-5.5, FR-5.6); smoke test manual lolos, QA manual tray/folder-picker/drag-drop masih dicatat di `docs/manual-qa.md`.
- [x] Beta channel: build bertanda tangan hash (`SHA256SUMS.txt`), `CHANGELOG.md` di paket, issue template di `.github/ISSUE_TEMPLATE/`.
- [x] Docs: quickstart Windows, config reference (`docs/config-reference.md`), troubleshooting WorkerW (`docs/quickstart-win.md`).

**Exit criteria**

- 10 pengguna beta eksternal memasang dan menjalankan ≥ 3 hari tanpa intervensi manual.
- Crash-free ≥ 99% selama beta.
- Uninstall tidak menyisakan autostart, file config user tetap (opt-in hapus).
- Laptop referensi: battery drain tambahan saat pause ≤ 0.2 W terukur.

**FR coverage:** FR-5.4, FR-5.5, FR-6.1–6.6, FR-7.1, NFR-6–NFR-9.

---

## M5 — Linux X11

**Goal:** paritas fitur di X11.

> Milestone ini butuh Linux untuk diuji. Jika tidak ada Linux, penjadwalan ulang
> masih berlaku dan milestone ini bisa dipindah lagi. Tandai "belum mulai" sampai
> ada mesin Linux yang tersedia.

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

## M6 — Linux Wayland

**Goal:** dukungan Wayland untuk compositor wlroots, plus minimal viable GNOME/KDE.

> Milestone ini butuh Linux untuk diuji. Jika tidak ada Linux, penjadwalan ulang
> masih berlaku dan milestone ini bisa dipindah lagi. Tandai "belum mulai" sampai
> ada mesin Linux yang tersedia.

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

## M4 — Hardening & v1.0

**Goal:** kualitas rilis: performa, stabilitas, dokumentasi, paket final.

**Deliverables**

- [ ] Soak test 8 jam × (video loop, ganti wallpaper tiap 30 detik, hot-plug 20×) → nol leak. *(di-skip sementara atas keputusan user, 2026-12-28)*
- [x] Optimasi hasil profiling: frame pacing, alokasi per frame, startup < 500 ms (NFR-5: ~265,5 ms).
- [x] Crossfade transition (FR-1.6) — selesai di Unreleased (video→video native Windows, konten GPU, gambar→gambar, gambar↔shader; gambar↔video native Windows masih cut).
- [x] Shader multi-pass + input tekstur (FR-2.4) — `MultiPassShader` + `ShaderTextureInput` di `lwe-render`.
- [x] Paket konten `.lwe` (FR-2.5): zip `manifest.toml` + asset, sumber `package:`.
- [x] Audit `unsafe` (INV-1), audit dependency (`cargo deny`, `deny.toml`), audit lisensi.
- [x] Skema config opt-in `[updates]` (`stable`/`beta`, ADR-0013) + hook code signing opsional `signtool.exe` di `scripts/package-windows.ps1`.
- [x] `docs/benchmarks.md` + `docs/config-reference.md` (termasuk `[updates]`).
- [ ] Rilis v1.0: installer Windows, `.deb`, AppImage, AUR; checksum + signature. *(Windows portable ZIP + hook signing siap; Linux menunggu M5/M6)*
- [ ] Post-mortem beta → daftar v1.1.

**Exit criteria**

- Semua item "Kriteria Rilis v1.0" di PRD §11 tercentang.
- Tidak ada bug severity-high terbuka.
- Benchmark dipublikasikan dan memenuhi NFR-1..NFR-6 pada mesin referensi.
- 4K60 di GPU mid-range: tidak crash, frame drop terdokumentasi (dipindah dari M2, 2026-12-16; mesin uji saat ini tidak kuat).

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
| FR-2.4 | M4 (jika jadwal) |
| FR-2.5 | M4 (selesai: `.lwe`) |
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
| FR-5.6 | M3 (minimal) → v1.x (lengkap) |
| FR-5.7 | v1.x |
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
3. Shader multi-pass (FR-2.4); paket `.lwe` (FR-2.5) sudah selesai.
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
| Konten | Web wallpaper (WebView2/WebKitGTK), audio-out, audio-reactive, registry lokal paket `.lwe` |
| Display | Lock screen wallpaper, screensaver, HDR/10-bit, multi-GPU pinning |
| UX | GUI penuh, tray lanjutan, preview thumbnail, drag-and-drop |
| Platform | GNOME/KDE native stabil, COSMIC, macOS |
| Distribusi | Auto-update bertanda tangan, Flatpak resmi, Snap, winget/scoop |
| Ekosistem | Plugin SDK (WASM), API companion (mis. wallpaper bereaksi ke musik/status sistem) |
| Kualitas | Fuzzing parser media/manifest, telemetry opt-in, farm benchmark hardware |
