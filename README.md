# LWEngine

**Live wallpaper engine yang ringan, native, dan jujur soal resource.** Wallpaper animasi dirender langsung di desktop — di belakang ikon dan jendela — tanpa jendela mengambang, tanpa mencuri fokus, tanpa Electron.

Dibangun dengan **Rust** + **wgpu** (DX12 di Windows, Vulkan di Linux).
Urutan platform: **Windows 10/11 → Linux X11 → Linux Wayland**.

![CI](https://github.com/yuutaa7x/lwengine/actions/workflows/ci.yml/badge.svg)
![status](https://img.shields.io/badge/status-M2%20selesai%202026--12--16%20--%20Windows%20Beta%20-green)
![platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-blue)
![language](https://img.shields.io/badge/language-Rust-dea584?logo=rust&logoColor=white)
![license](https://img.shields.io/badge/license-TBD-lightgrey)

> ## 🚧 Status: M2 selesai (2026-12-16) — M3 Windows Beta berjalan
>
> Di Windows, `lwed` menempelkan window ke `WorkerW` di belakang ikon desktop,
> merender gambar (PNG/JPEG/WebP/AVIF), video, atau shader WGSL, dan pulih
> sendiri setelah `explorer.exe` restart. Backend Linux (M5–M6) belum ada; di
> sana daemon masih `headless`.
>
> Yang bisa dicoba sekarang: `lwe set image:<file> --all`,
> `lwe set video:<file> --all`, `lwe set shader:plasma`, `lwe get`,
> `lwe pause` / `lwe resume`, `lwe autostart on|off|status`, `lwe status --json`,
> `lwe doctor`, dan `cargo run -p lwe-render --example gradient`.
> Power rules (fullscreen, lock, display off, battery), supervisor, skrip
> packaging, serta tray icon dan GUI `lwe-gui` sudah ada (`cargo run -p lwe-gui`).

---

## Daftar Isi

- [Kenapa LWEngine](#kenapa-lwengine)
- [Fitur yang ditargetkan](#fitur-yang-ditargetkan)
- [Dukungan platform](#dukungan-platform)
- [Arsitektur](#arsitektur)
- [Persyaratan sistem](#persyaratan-sistem)
- [Build dari source](#build-dari-source)
- [Penggunaan](#penggunaan)
- [Konfigurasi](#konfigurasi)
- [Roadmap](#roadmap)
- [Struktur repository](#struktur-repository)
- [Target performa](#target-performa)
- [Berkontribusi](#berkontribusi)
- [FAQ](#faq)
- [Lisensi](#lisensi)

---

## Kenapa LWEngine

Live wallpaper di desktop hari ini punya dua pilihan yang sama-sama tidak menyenangkan:

| Pendekatan | Masalahnya |
| --- | --- |
| Aplikasi proprietary besar | Puluhan proses, CPU tinggi saat video, akun daring, iklan, tidak transparan |
| Script (`xwinwrap`, `mpvpaper`, PowerShell + VLC) | Rapuh: putus saat explorer/compositor restart, tidak multi-monitor aware, tanpa UI/config yang jelas, tidak peduli baterai |

LWEngine mengambil jalan ketiga: **satu daemon kecil yang berperilaku benar pada kasus-kasus yang membuat solusi script gagal.**

- **Tahan shell restart.** Explorer Windows bisa membunuh `WorkerW` kapan saja (ganti resolusi, toggle ikon desktop, update). LWEngine punya watchdog yang me-re-attach dalam ≤ 2 detik.
- **Multi-monitor & mixed DPI.** Satu surface per monitor, ID monitor stabil (EDID hash) sehingga reorder kabel tidak menukar wallpaper.
- **Hemat daya secara default.** Pause otomatis saat aplikasi fullscreen, sesi terkunci, layar mati, atau battery di bawah threshold.
- **Frame pacing monotonic.** Tidak ada `sleep(1/fps)` yang menumpuk drift; mengikuti `vblank` dan timestamp video.
- **Config-first.** TOML yang bisa di-commit ke dotfiles, hot-reload, dan bisa dikontrol penuh lewat CLI.
- **Native.** Satu binary kecil, decode video via FFmpeg in-process (opsional saat build dari source, dibundel di rilis Windows), render via `wgpu` — bukan Chromium yang dibungkus.

---

## Fitur yang ditargetkan

Legenda: **P0** = wajib v1.0 · **P1** = target v1.0 jika jadwal memungkinkan · **P2** = pasca-1.0.
Detail requirement dan acceptance criteria ada di [`docs/PRD.md`](docs/PRD.md).

### Konten

| Fitur | Prio |
| --- | --- |
| Gambar statis — PNG, JPEG, WebP, AVIF | P0 |
| Video — MP4/MOV (H.264, HEVC), WebM (VP9), loop seamless | P0 |
| Shader prosedural WGSL (`time`, `resolution` uniform) + hot-reload | P0 |
| Shader multi-pass & input tekstur (image/video sebagai sampler) | P1 |
| Paket konten `.lwp` (zip: `manifest.toml` + asset) | P1 |
| Wallpaper web (HTML/CSS/JS) via WebView2 / WebKitGTK | P2 |
| Audio-out & shader audio-reactive | P2 |

### Display & integrasi shell

| Fitur | Prio |
| --- | --- |
| Windows: tempel ke `WorkerW` di belakang ikon desktop, tanpa taskbar/Alt+Tab | P0 |
| Windows: auto re-attach saat `explorer.exe` restart | P0 |
| Hot-plug monitor, resize, DPI per layar | P0 |
| Linux X11: window `_NET_WM_WINDOW_TYPE_DESKTOP`, semua desktop, tidak fokus | P0 |
| Linux Wayland (wlroots): layer-shell layer `background` — Sway, Hyprland, labwc, Wayfire | P0 |
| GNOME Shell extension / KDE Plasma wallpaper plugin | P1 |
| Lock screen & screensaver mode | P2 |

### Kontrol & operasional

| Fitur | Prio |
| --- | --- |
| CLI `lwe`: `list`, `get`, `set`, `library`, `pause`, `resume`, `reload`, `status`, `doctor`, `logs` | P0 |
| IPC lokal (named pipe / Unix socket), same-user, JSON lines | P0 |
| Hot-reload config | P0 |
| Pause: fullscreen, session lock, layar mati, battery threshold | P0 |
| Supervisor + restart backoff + fallback wallpaper statis | P0 |
| Playlist, jadwal waktu, crossfade | P1 |
| Tray icon & GUI settings minimal | P1 |
| Auto-update bertanda tangan | P2 |

### Distribusi

| Fitur | Prio |
| --- | --- |
| Windows: installer per-user (tanpa UAC) + portable ZIP | P0 |
| Linux: `.deb`, AppImage, AUR | P0 |
| Code signing Windows | P1 |
| Flatpak, winget, Scoop | P2 |

---

## Dukungan platform

| Platform | Shell / Compositor | Target | Keterangan |
| --- | --- | --- | --- |
| Windows 10 21H2+ | Explorer | **v1.0 (primary)** | WorkerW attach, DX12 |
| Windows 11 22H2+ | Explorer | **v1.0 (primary)** | Diuji terpisah karena perilaku shell berbeda |
| Linux | X11 (KDE, XFCE, i3, GNOME X11) | **v1.0** | Desktop-type window via EWMH |
| Linux | wlroots: Sway, Hyprland, labwc, Wayfire | **v1.0** | `wlr-layer-shell` background |
| Linux | GNOME Wayland | v1.x | Butuh ekstensi Shell — tidak ada API wallpaper global di Wayland |
| Linux | KDE Plasma Wayland | v1.x | QML wallpaper plugin |
| macOS | — | Tidak dijanjikan | Abstraksi platform disiapkan, bukan komitmen |

**Catatan penting soal Wayland:** Wayland sengaja tidak punya API "set wallpaper global". Layer-shell hanya bekerja di compositor berbasis wlroots. GNOME dan KDE memerlukan plugin di sisi shell, sehingga dukungannya menyusul dan tidak akan pernah "sama persis" dengan X11. `lwe doctor` akan memberi tahu compositor mana yang terdeteksi dan apa yang didukung.

---

## Arsitektur

Dua proses, satu workspace Cargo. Daemon memiliki display dan render loop; CLI hanya berbicara lewat IPC lokal.

```
┌───────────────┐    IPC lokal (JSON lines)   ┌────────────────────────┐
│  lwe (CLI)    │ ──────────────────────────► │  lwed (daemon)         │
│  lwe-ui (P1)  │ ◄────────────────────────── │  supervisor + state    │
└───────────────┘                             └───────┬────────────────┘
                                                      │
                    ┌─────────────────────────────────┼──────────────────────┐
                    ▼                                 ▼                      ▼
            lwe-core (config,              lwe-platform (trait +        lwe-media
            scheduler, policy)              impl win32/x11/wlroots)      (image/video)
                    │                                 │                      │
                    └──────────────► lwe-render (wgpu, shader, pacing) ◄─────┘
```

Alur satu frame:

1. **Source** (`lwe-media`) menghasilkan frame: tekstur gambar, frame video hasil decode, atau shader yang dieksekusi GPU.
2. **Decode** terjadi di worker thread; frame masuk ke channel bounded (drop-oldest) agar render thread tidak pernah menunggu.
3. **Renderer** (`lwe-render`) meng-upload frame (zero-copy ring buffer bila memungkinkan), menerapkan mode fit dan color management, lalu present ke surface monitor.
4. **Platform backend** memiliki window/surface dan melaporkan event OS: hot-plug, shell restart, session lock, occlusion.
5. **Core** memegang kebijakan: wallpaper mana untuk monitor mana, kapan pause, kapan turunkan fps.

Prinsip yang dijaga ketat (detail di [`AGENTS.md`](AGENTS.md) §5):

- `lwe-core` tidak mengandung tipe OS apa pun.
- `unsafe` hanya boleh ada di `lwe-platform`, selalu dengan komentar `// SAFETY:`.
- Satu surface per monitor, tidak ada state render global.
- Config adalah satu-satunya sumber kebenaran; state runtime tidak dipersist diam-diam.
- Semua loop bisa dibatalkan dan shutdown bersih ≤ 200 ms.
- Tidak pernah butuh admin/root, tidak memasang service sistem.

---

## Persyaratan sistem

### Runtime (target)

| | Minimum | Rekomendasi |
| --- | --- | --- |
| OS | Windows 10 21H2 / distro Linux dengan Vulkan | Windows 11 23H2 / Linux kernel 6.x |
| GPU | Mendukung DX12 (Win) atau Vulkan 1.2 (Linux) | GPU diskrit/mid-range dengan decode HW |
| RAM | 4 GB | 8 GB+ |
| Storage | 100 MB (tanpa library wallpaper) | Sesuai ukuran koleksi video |

### Build dari source

- **Rust** stable (MSRV 1.85, edition 2024). `rust-toolchain.toml` memakai channel
  `stable` supaya host Windows MSVC maupun GNU sama-sama bisa.
- **Windows:** disarankan toolchain MSVC + Visual Studio Build Tools
  ("Desktop development with C++") dan Windows SDK. Alternatif tanpa Visual
  Studio: toolchain GNU (`rustup default stable-x86_64-pc-windows-gnu`).
  Catatan: `Cargo.lock` mem-pin `socket2` ke 0.6.3 karena 0.6.6 gagal di-compile
  pada target `windows-gnu`; jangan bump tanpa menguji ulang jalur GNU.
- **Linux:** `build-essential`, `pkg-config`, `libvulkan-dev`, `libwayland-dev`,
  `libxkbcommon-dev` (dua terakhir dibutuhkan untuk contoh `winit`).
- **Video (opsional, M2):** ffmpeg development libraries (`libavcodec`,
  `libavformat`, `libavutil`, `libswscale`, `libavfilter`). Build GNU yang
  memakai fitur `video-ffmpeg` butuh DLL MSYS2 di samping `lwed.exe` dan
  `lwe-gui.exe`; rilis Windows sudah membundelnya lewat
  `scripts/bundle-dlls.ps1`.
  - Debian/Ubuntu: `libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libavfilter-dev`
  - Windows: build ffmpeg atau gunakan vcpkg/MSYS2. Tanpa ini, build default
    memakai proses `ffmpeg`/`ffprobe` di `PATH`; sisa aplikasi tetap berjalan.

---

## Build dari source

```bash
git clone https://github.com/yuutaa7x/lwengine.git
cd lwengine

# build semua crate
cargo build --workspace

# jalankan daemon (Windows: langsung menempel ke desktop)
cargo run -p lwe-daemon -- --verbose

# di terminal lain: cek status
cargo run -p lwe-cli -- status --json

# bukti render: window 1280x720 dengan gradient animasi
cargo run -p lwe-render --example gradient

# benchmark offscreen
cargo run --release -p lwe-bench -- --frames 300

# quality gates
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

### Windows (toolchain GNU): jalankan `lwed.exe` tanpa MSYS2 di `PATH`

Build dengan `--features video-ffmpeg` meng-import FFmpeg dan ±113 DLL MSYS2
(`swscale-10.dll`, `avcodec-63.dll`, `libwinpthread-1.dll`, …). Kalau folder
`C:\msys64\mingw64\bin` tidak ada di `PATH`, Windows menampilkan dialog
`System Error` "code execution cannot proceed" dan nama DLL-nya berbeda-beda.
FFmpeg tidak bisa di-link statis di sini (konflik simbol di MSYS2), jadi
binernya dibundel dengan DLL-nya:

```powershell
# PowerShell (skrip otomatis menyetel PATH/PKG_CONFIG_PATH/LIBCLANG_PATH/FFMPEG_DIR)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/bundle-dlls.ps1
".\dist\lwed.exe"
```

```bash
# Git Bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/bundle-dlls.ps1
./dist/lwed.exe
```

`scripts/bundle-dlls.ps1` dan `scripts/package-windows.ps1` default ke
`--features video-ffmpeg`: daemon, CLI, dan GUI memakai decoder in-process
(termasuk thumbnail video/AVIF) sehingga pengguna tidak perlu `ffmpeg.exe`
eksternal. `dist/` berisi `lwed.exe`, `lwe.exe`, `lwe-gui.exe`, ikon, dan DLL
yang dibutuhkan; folder ini tidak di-commit. Tanpa `--features video-ffmpeg`
(mis. `-Features @()`), binary tidak butuh DLL tambahan, tetapi hanya punya
decoder subprocess yang mencari `ffmpeg`/`ffprobe` di `PATH`.

Logging:

```bash
# Windows (PowerShell)
$env:RUST_LOG="lwe_core=debug,lwe_render=debug,lwe_platform=trace"; cargo run -p lwe-daemon

# Linux
RUST_LOG=lwe_core=debug,lwe_render=debug,lwe_platform=trace cargo run -p lwe-daemon
```

---

## Penggunaan

Status tiap perintah pada M1:

| Perintah | Status |
| --- | --- |
| `lwe doctor` | ✅ tersedia |
| `lwe config path \| show \| validate` | ✅ tersedia |
| `lwe logs --tail N` | ✅ tersedia |
| `lwe ping`, `status`, `list` | ✅ tersedia (daemon harus berjalan) |
| `lwe set`, `pause`, `resume`, `reload` | ✅ tersedia (Windows) |
| `lwe library add \| scan` | 🚧 M2 |

```bash
# cek instalasi
lwe doctor

# inspeksi config (tanpa daemon)
lwe config path
lwe config show
lwe config validate

# daemon: jalankan di terminal terpisah
lwed --verbose

# monitor yang terdeteksi (Windows: monitor desktop sungguhan)
lwe list
lwe status --json

# log
lwe logs --tail 50
```

Target antarmuka setelah M1/M2:

```bash
# pasang wallpaper ke satu monitor
lwe set "DEL41A2:0x0A1B" "video:aurora.mp4"

# pasang ke semua monitor
lwe set --all "shader:plasma.wgsl"

# kelola library
lwe library add "D:/Wallpapers"
lwe library scan

# kontrol runtime
lwe pause --reason manual
lwe resume
lwe reload
```

Semua subcommand mendukung `--json` (P1) untuk scripting dan otomasi.

---

## Konfigurasi

Lokasi file config (via crate `directories`):

- **Windows:** `%APPDATA%\LWEngine\config.toml`
- **Linux:** `~/.config/lwengine/config.toml`

Contoh:

```toml
[general]
pause_on_fullscreen = true
pause_on_battery_below = 20
crossfade_ms = 400     # transisi antar wallpaper/playlist; 0 = potong langsung
library = ["~/Pictures/Wallpapers"]

[media]
# Tinggi maksimum hasil decode untuk gambar & video.
# 0 = setinggi monitor; 720 = hemat resource; isi manual kalau perlu.
max_height = 0
# auto = pakai decode GPU (D3D11VA) bila sumber jauh lebih besar dari output,
# off  = selalu decode di CPU.
hw_decode = "auto"

# ID monitor stabil: hash EDID + connector, bukan index.
[monitor."DEL41A2:0x0A1B"]
wallpaper = "video:aurora.mp4"
fit = "cover"          # cover | contain | stretch | center

[monitor."GSM5B7F:0x1C2D"]
wallpaper = "shader:plasma.wgsl"
fit = "stretch"

[default]
wallpaper = "image:fallback.jpg"
```

Aturan kompatibilitas:

- Field yang tidak dikenal **tidak** membuat daemon gagal start (aman untuk versi lama/maju).
- Nilai yang tidak valid gagal dengan pesan yang menyebut path-nya, mis. `monitor."DEL41A2:0x0A1B".fit`.
- Rilis Windows membawa decoder FFmpeg in-process (`video-ffmpeg`) untuk video dan AVIF, termasuk thumbnail GUI. Build dari source tanpa fitur itu memakai proses `ffmpeg`/`ffprobe` di `PATH` (lihat ADR-0005/ADR-0006); tanpa FFmpeg, `image:` (PNG/JPEG/WebP) dan `shader:` tetap jalan, sedangkan `video:`/AVIF gagal dengan pesan yang jelas.
- `hw_decode = "auto"` memakai GPU (D3D11VA) hanya saat sumber jauh lebih tinggi dari output, mis. 4K di layar 1080p. Kalau driver atau file tidak mendukung, decode otomatis jatuh ke software.
- Perubahan config di-reload otomatis; perubahan yang butuh restart dilaporkan eksplisit.

---

## Roadmap

Ringkasan; detail exit criteria per milestone di [`docs/ROADMAP.md`](docs/ROADMAP.md).

| Milestone | Fokus | Status |
| --- | --- | --- |
| **M0** | Fondasi workspace, config, logging, IPC skeleton, CI 3 target | ✅ Selesai |
| **M1** | Windows shell integration (WorkerW), gambar + shader, multi-monitor | ✅ Selesai (multi-monitor & AVIF belum diuji) |
| **M2** | Media pipeline: video, HW decode, frame pacing, auto-downscale, library watcher | ✅ Selesai (2026-12-16; 4K60 pindah ke M4) |
| **M3** | Windows beta: power rules, autostart, installer, tray | 🚧 Deliverable selesai; sisa QA manual & beta eksternal |
| **M4** | Hardening, benchmark, dokumentasi, rilis **v1.0** | Belum mulai |
| **M5** | Linux X11: desktop window, EWMH, `.deb` + AppImage | Belum mulai (butuh Linux) |
| **M6** | Linux Wayland: layer-shell, prototipe GNOME/KDE | Belum mulai (butuh Linux) |

Urutan milestone ditentukan exit criteria, bukan target tanggal.

---

## Struktur repository

Backend `win32` sudah ada (M1); `x11` menyusul di M5 dan `wayland` di M6. M4 adalah Hardening & v1.0 karena tidak ada mesin Linux untuk memverifikasi X11/Wayland.

```
lwengine/
├─ Cargo.toml                 # workspace root, lints & profile bersama
├─ Cargo.lock                 # dikomit (repo berisi binary)
├─ rust-toolchain.toml        # channel stable + rustfmt/clippy
├─ AGENTS.md                  # aturan kerja untuk agent & kontributor
├─ docs/
│  ├─ PRD.md                  # requirement + acceptance criteria (FR-*, NFR-*)
│  ├─ ROADMAP.md              # M0–M6, traceability, garis potong
│  ├─ adr/                    # Architecture Decision Records
│  ├─ benchmarks.md           # hasil benchmark per hardware
│  └─ manual-qa.md            # checklist QA yang tidak bisa di-CI
├─ crates/
│  ├─ lwe-core/               # config, monitor ID, policy, IPC, logging, paths
│  ├─ lwe-platform/           # trait DisplayBackend + backend headless
│  ├─ lwe-render/             # wgpu device, gradient pipeline, fit math, offscreen
│  ├─ lwe-media/              # kontrak FrameSource (decode di M2)
│  ├─ lwe-daemon/             # binary `lwed`
│  ├─ lwe-cli/                # binary `lwe`
│  └─ lwe-bench/              # harness benchmark
└─ assets/test/               # media uji kecil & berlisensi jelas
```

Arah dependency tidak boleh dibalik: `lwe-core` tidak boleh tahu platform, GPU, atau codec. `lwe-platform` tidak boleh bergantung pada `lwe-render` atau `lwe-media`.

---

## Target performa

Diukur dengan `lwe-bench` pada mesin referensi yang dicatat di `docs/benchmarks.md`.

| Skenario | Target |
| --- | --- |
| Wallpaper statis 1080p (idle) | ≤ 2% CPU 1 core |
| Video 1080p60, HW decode | ≤ 8% CPU 1 core, ≤ 0.5% frame drop |
| GPU time per frame 1080p | ≤ 4 ms (video), ≤ 2 ms (shader) |
| RSS daemon, 1 monitor | ≤ 150 MB |
| Start → frame pertama | ≤ 500 ms |
| Shutdown bersih | ≤ 200 ms |
| Ukuran installer | ≤ 60 MB (dengan bundled ffmpeg; terukur 51,6 MB); ≤ 25 MB tanpa bundled ffmpeg |
| Crash-free session | ≥ 99.5% |

Angka ini adalah **budget**, bukan klaim hasil. Benchmark akan dipublikasikan setiap akhir milestone.

---

## Berkontribusi

Kontribusi sangat diterima, terutama:

- **Bug report platform** — sertakan OS build, GPU + driver, dan compositor/DE.
- **Backend compositor baru** — lihat playbook "Add a platform backend" di `AGENTS.md`.
- **Test media** — kecil, berlisensi jelas, dan boleh didistribusikan.
- **Benchmark** — hasil di hardware berbeda sangat membantu.

Sebelum mulai:

1. Baca [`AGENTS.md`](AGENTS.md) — berisi invariant arsitektur, coding standards, dan Definition of Done.
2. Baca [`docs/PRD.md`](docs/PRD.md) — pastikan perubahanmu memetakan ke `FR-*`/`NFR-*`.
3. Buka issue dulu untuk perubahan besar (backend baru, dependency berat, perubahan schema config).
4. Commit message mengikuti Conventional Commits: `feat:`, `fix:`, `docs:`, `refactor:`, `perf:`, `test:`, `chore:`.
5. PR kecil dan fokus lebih cepat di-review. Sertakan bukti verifikasi (test, benchmark, atau langkah QA).

Kode dan commit message berbahasa Inggris; dokumen pengguna berbahasa Indonesia.

---

## FAQ

**Apakah ini butuh admin/root?**
Tidak. Autostart per-user (Run key/Task Scheduler di Windows, `systemd --user` di Linux). Tidak ada service sistem.

**Apakah menguras baterai?**
Itu justru fokus utama. Default: pause saat fullscreen, session lock, layar mati, dan battery di bawah 20%. Wallpaper statis idle ditargetkan ≤ 2% CPU. Dampak baterai akan diukur dan dipublikasikan, bukan diklaim.

**Kenapa Windows dulu, bukan Linux?**
API shell Windows (WorkerW) stabil dan terdokumentasi, dan basis penggunanya paling besar. Linux menyusul di M5–M6. Penomoran milestone di-`docs/` diubah: M4 sekarang Hardening & v1.0, M5 X11, M6 Wayland — karena Linux tidak ada untuk testing, tidak ada yang bisa memverifikasi M5/M6 sekarang.

**Bagaimana dengan GNOME/KDE Wayland?**
Butuh plugin di sisi shell karena Wayland tidak punya API wallpaper global. Ini P1 dan akan hadir sebagai ekstensi/plugin, bukan trik XWayland.

**Apakah video 4K jalan?**
Target: ya, dengan hardware decode bila tersedia. Batas praktisnya bergantung GPU dan decoder; `lwe doctor` akan melaporkan kemampuan mesinmu.

**Apakah ada telemetri?**
Tidak ada network call apa pun tanpa opt-in eksplisit. Library wallpaper tidak pernah diunggah. Default sepenuhnya offline.

**Bisa dipakai di OBS / streaming?**
Wallpaper dirender di desktop, jadi tertangkap oleh `Display Capture`. Untuk `Window Capture` mungkin tidak terlihat karena window berada di belakang desktop — gunakan display capture.

**Apakah config bisa di-commit ke dotfiles?**
Ya, itulah salah satu alasannya TOML dan CLI-first. ID monitor berbasis EDID membuat config tetap valid saat kabel ditukar.

**Kenapa Rust?**
Butuh kontrol memori dan FFI tanpa GC di jalur render, binary kecil, dan `wgpu` memberi satu API GPU untuk Windows (DX12) dan Linux (Vulkan) dengan shader WGSL.

---

## Lisensi

Belum diputuskan — kandidat: **MIT OR Apache-2.0** (dual, seperti mayoritas ekosistem Rust).

Catatan penting: jika video diaktifkan, build akan menautkan FFmpeg yang berlisensi **LGPL** (atau GPL tergantung opsi build). Distribusi binary wajib mematuhi lisensi tersebut dan mempertimbangkan paten codec (H.264/HEVC). Keputusan lisensi final akan dicatat sebagai ADR di `docs/adr/`.

---

## Dokumen terkait

- [`docs/PRD.md`](docs/PRD.md) — product requirements lengkap dengan ID dan acceptance criteria
- [`docs/ROADMAP.md`](docs/ROADMAP.md) — milestone, exit criteria, traceability, garis potong
- [`AGENTS.md`](AGENTS.md) — aturan kerja, invariant arsitektur, playbook, Definition of Done

---

Dibangun dengan [wgpu](https://wgpu.rs), [winit](https://github.com/rust-windowing/winit), [FFmpeg](https://ffmpeg.org), dan ekosistem Rust.
