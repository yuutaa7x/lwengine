# LWEngine — Product Requirements Document

| Field | Nilai |
| --- | --- |
| Produk | LWEngine — Live Wallpaper Engine |
| Versi dokumen | 0.1 (draft) |
| Status | Draft untuk implementasi |
| Target rilis pertama | v1.0 (Windows first, lalu Linux) |
| Terakhir diperbarui | 12 Desember 2026 |
| Dokumen terkait | [ROADMAP.md](./ROADMAP.md) · [AGENTS.md](../AGENTS.md) |

> Konvensi: requirement diberi ID stabil (`FR-*`, `NFR-*`). Roadmap merujuk ID ini, dan setiap test/PR wajib menyebut ID yang dipenuhi.

---

## 1. Ringkasan & Visi

LWEngine adalah live wallpaper engine open-source yang ditulis dengan Rust: ringan, hemat baterai, dan native di setiap platform. Wallpaper animasi (video, gambar, shader prosedural, dan nanti web) dirender langsung ke desktop **di belakang ikon dan jendela**, tanpa jendela yang mengambang dan tanpa mencuri fokus.

Urutan platform: **Windows 10/11 lebih dulu** (pasar terbesar, API paling stabil), lalu **Linux X11**, lalu **Wayland** (wlroots → GNOME/KDE).

Yang membedakan:

- **Native, bukan Electron.** Satu daemon kecil, render via `wgpu` (D3D12/DX12-first di Windows, Vulkan di Linux).
- **Hemat daya secara default.** Pause otomatis saat fullscreen, battery, lock screen; frame pacing berbasis `vblank`, bukan `sleep`.
- **CLI-first, GUI belakangan.** Semua fitur bisa dikontrol lewat `lwe`, sehingga otomasi dan testing mudah.
- **Config file yang bisa di-commit.** TOML stabil, hot-reload, cocok untuk dotfiles.

### Non-goals v1.0

- Bukan marketplace/konten berbayar. Library = folder lokal milik user.
- Bukan wallpaper engine untuk macOS (ditunda; abstraksi platform harus memungkinkan).
- Tidak mendukung DRM/KMS tanpa compositor (`startx` + tanpa DE) di v1.0.
- Tidak ada remote control dari jaringan; IPC hanya lokal, same-user.
- Tidak ada audio-out wallpaper pada v1.0 (video selalu mute).

---

## 2. Masalah & Peluang

Pengguna yang ingin desktop "hidup" hari ini harus memilih:

1. Aplikasi proprietary yang berat (puluhan proses, CPU tinggi saat video, iklan/akun daring).
2. Trik script rapuh (`mpvpaper`, `xwinwrap`, PowerShell + VLC) yang putus setiap kali shell/compositor restart, tidak punya UI, dan tidak multi-monitor aware.
3. Tidak melakukan apa pun karena opsi yang ada menguras baterai laptop.

Peluangnya: engine kecil, jujur soal resource, dan berperilaku benar pada kasus-kasus yang membuat solusi script gagal — explorer restart, hot-plug monitor, DPI berbeda per layar, sesi terkunci, dan compositor Wayland yang tidak punya API wallpaper global.

---

## 3. Target Pengguna & Persona

| Persona | Kebutuhan utama | Kesuksesan |
| --- | --- | --- |
| **Rizky — power user / dev** | CLI, config TOML, hot-reload, perilaku deterministik, bisa dipantau | Bisa assign wallpaper per monitor lewat config dan melihat `lwe status` |
| **Dewi — desainer / streamer** | Video 4K mulus, tidak mengganggu OBS/fullscreen game | Video 60fps tanpa frame drop; pause otomatis saat fullscreen |
| **Bagas — pengguna laptop** | Tidak menguras baterai, tidak bikin fan nyala | Idle CPU < 2%, battery impact terukur dan didokumentasikan |
| **Sari — pengguna Linux (Sway/Hyprland)** | Wallpaper animasi di Wayland tanpa XWayland hack | Layer-shell background bekerja di Sway, Hyprland, labwc |

---

## 4. Metrik Keberhasilan

| Metrik | Target v1.0 | Cara ukur |
| --- | --- | --- |
| Retensi 7 hari (pengguna beta) | ≥ 50% masih aktif | Opt-in local counter + laporan manual |
| Crash-free session | ≥ 99.5% | Crash handler + log agregat (opt-in) |
| Idle CPU, wallpaper statis 1080p | ≤ 2% (1 core) | Benchmark suite `lwe-bench` |
| CPU wallpaper video 1080p60 HW decode | ≤ 8% (1 core) | Benchmark suite |
| Frame drop video 1080p60 | ≤ 0.5% frame dalam 10 menit | Counter internal + `lwe status` |
| RAM daemon (1 monitor, video) | ≤ 150 MB RSS | Benchmark suite |
| Waktu start daemon → frame pertama | ≤ 500 ms | Benchmark suite |
| Instalasi tanpa admin/root | 100% | Manual QA checklist |

---

## 5. Requirement Fungsional

Prioritas: **P0** = wajib untuk v1.0, **P1** = target v1.0 jika jadwal memungkinkan, **P2** = pasca v1.0.

### 5.1 Library & Assignment (FR-1)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-1.1 | Deteksi monitor otomatis dengan **stable ID** (bukan index), tahan terhadap reorder kabel dan replug. Windows: device name + EDID hash; Linux: connector name + EDID hash. | P0 |
| FR-1.2 | Assign wallpaper per monitor; monitor tanpa assignment memakai `default`. | P0 |
| FR-1.3 | Library berupa folder yang di-watch; file baru otomatis terindeks (debounce 500 ms). | P0 |
| FR-1.4 | Mode fit per monitor: `cover`, `contain`, `stretch`, `center`. | P0 |
| FR-1.5 | Playlist per monitor dengan interval dan urutan (sequential/shuffle) + opsi pause saat fullscreen. | P1 |
| FR-1.6 | Transisi `crossfade` antar wallpaper (durasi configurable, default 400 ms; `0` = cut). Video→video di Windows, konten GPU, gambar→gambar, dan gambar↔shader sudah didukung; gambar↔video native Windows masih cut. | P1 |
| FR-1.7 | Jadwal berbasis waktu (mis. pagi: shader; malam: video) dengan timezone lokal. | P2 |

### 5.2 Tipe Konten (FR-2)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-2.1 | Gambar statis: PNG, JPEG, WebP (decode via `image`), AVIF (decode via `ffmpeg`, lihat ADR-0006); tanpa GPU readback. | P0 |
| FR-2.2 | Video: MP4/MOV (H.264, HEVC) dan WebM (VP9); loop seamless; frame timing mengikuti fps sumber, tanpa fps cap. | P0 |
| FR-2.3 | Shader prosedural WGSL single-pass dengan uniform `time`, `resolution`, `mouse` (mouse = 0 di background). | P0 |
| FR-2.4 | Shader multi-pass + input tekstur (image/video sebagai sampler). | P1 |
| FR-2.5 | Paket konten `.lwe` = zip berisi `manifest.toml` + asset, sehingga satu wallpaper bisa terdiri dari shader/gambar/video + berkas pendukung. | P1 |
| FR-2.6 | Wallpaper web (HTML/CSS/JS) via WebView2 (Windows) dan WebKitGTK (Linux), offscreen render. | P2 |
| FR-2.7 | Audio-out untuk video (default mute). | P2 |
| FR-2.8 | Audio-reactive shader (FFT dari output/line-in). | P2 |
| FR-2.9 | Auto-downscale: sumber gambar/video di-scale ke tinggi maksimum `[media] max_height` (default `0` = setinggi monitor, tidak pernah lebih kecil dari 240p). Video 4K di monitor 1080p hanya didecode/diupload sebesar yang tampil. | P0 |

### 5.3 Renderer (FR-3)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-3.1 | Render via `wgpu`; backend Windows: DX12 (fallback DX11 tidak didukung wgpu → fallback ke GL bila perlu); Linux: Vulkan. | P0 |
| FR-3.2 | Present mode mengikuti display refresh dengan vsync; tidak ada busy-loop. Frame pacing pakai clock monotonik + `FrameLimiter` terpusat. | P0 |
| FR-3.3 | Skala dan DPI per monitor benar (Per-Monitor DPI Awareness V2 di Windows). | P0 |
| FR-3.4 | Warna: input di-decode ke linear, output sRGB; tidak ada color banding yang terlihat pada gradient test. | P0 |
| FR-3.5 | Zero-copy path: frame video di-upload ke GPU sekali per frame (staging ring buffer, bukan alokasi per frame). | P0 |
| FR-3.6 | Pemilihan adapter GPU (default: GPU yang men-drive monitor; override lewat config). | P1 |
| FR-3.7 | HDR / 10-bit output. | P2 |

### 5.4 Integrasi Shell & Display (FR-4)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-4.1 | **Windows**: satu window per monitor, di-`SetParent` ke `WorkerW` yang berada di belakang ikon desktop; tidak muncul di taskbar/Alt+Tab; tidak mencuri fokus. | P0 |
| FR-4.2 | **Windows**: auto re-attach bila `explorer.exe` restart atau `WorkerW` hilang (watchdog ≤ 2 s), termasuk saat user toggle "Show desktop icons". | P0 |
| FR-4.3 | **Windows**: hot-plug monitor → window baru dibuat/dihapus tanpa restart daemon; resolusi berubah → surface di-resize. | P0 |
| FR-4.4 | **Linux X11**: window bertipe desktop (`_NET_WM_WINDOW_TYPE_DESKTOP`), `_NET_WM_STATE_BELOW`, tampil di semua desktop, tanpa dekorasi, tidak fokus. | P0 |
| FR-4.5 | **Linux Wayland (wlroots)**: layer-shell `background` layer, anchor ke keempat sisi; mendukung Sway, Hyprland, labwc, Wayfire. | P0 |
| FR-4.6 | **Linux**: deteksi backend saat runtime (Wayland vs X11 vs XWayland) dan pilih strategi yang benar; pesan error jelas bila compositor tidak mendukung. | P0 |
| FR-4.7 | **GNOME**: ekstensi Shell yang menghost renderer sebagai background. | P1 |
| FR-4.8 | **KDE Plasma**: wallpaper plugin (QML) yang memanggil daemon/renderer. | P1 |
| FR-4.9 | Lock screen / screensaver mode. | P2 |

### 5.5 Control Plane (FR-5)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-5.1 | CLI `lwe` dengan subcommand: `list`, `get`, `set`, `library`, `pause`, `resume`, `reload`, `status`, `doctor`, `logs`. | P0 |
| FR-5.2 | IPC lokal: named pipe (Windows) / Unix domain socket (Linux), line-delimited JSON, hanya same-user (ACL/SO_PEERCRED). | P0 |
| FR-5.3 | Config hot-reload tanpa restart; perubahan yang butuh restart dilaporkan eksplisit. | P0 |
| FR-5.4 | `lwe doctor` memeriksa: GPU/adapter, dukungan compositor, permission, folder library, versi ffmpeg, dan status attach. | P0 |
| FR-5.5 | Tray icon: pause/resume, ganti wallpaper cepat, buka config, keluar. | P1 |
| FR-5.6 | GUI settings minimal (pilih library, assign per monitor, atur power rules). | P1 |
| FR-5.7 | Machine-readable output (`--json`) untuk semua subcommand. | P1 |

### 5.6 Lifecycle & Power (FR-6)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-6.1 | Autostart saat login; Windows: Task Scheduler/Run key tanpa admin. Linux: unit `systemd --user`. | P0 |
| FR-6.2 | Pause saat aplikasi fullscreen aktif (Windows: `SHQueryUserNotificationState`; Linux: heuristik via `_NET_ACTIVE_WINDOW` + geometri, wlroots: toplevel state). | P0 |
| FR-6.3 | Pause saat sesi terkunci / layar mati (Windows: `WTSRegisterSessionNotification`; Linux: `org.freedesktop.ScreenSaver` / DPMS). | P0 |
| FR-6.4 | Pause saat battery dan battery < threshold (default: pause di bawah 20%, configurable). | P0 |
| FR-6.5 | Supervisor: renderer crash → restart dengan backoff eksponensial (max 5x/menit), lalu fallback ke wallpaper statis. | P0 |
| FR-6.6 | Turunkan fps saat wallpaper tidak terlihat (monitor off, workspace lain di Wayland). | P1 |
| FR-6.7 | Idle memory reclaim: lepas decoder & tekstur saat pause > 10 menit. | P1 |

### 5.7 Packaging & Update (FR-7)

| ID | Requirement | Prio |
| --- | --- | --- |
| FR-7.1 | Windows: installer per-user (MSI/EXE), tanpa UAC, plus portable ZIP. | P0 |
| FR-7.2 | Linux: `.deb`, AppImage, paket AUR. | P0 |
| FR-7.3 | Flatpak untuk Linux (dengan catatan keterbatasan layer-shell). | P2 |
| FR-7.4 | Code signing Windows (EV/OV). | P1 |
| FR-7.5 | Auto-update opt-in dengan signature verification. | P2 |

---

## 6. Requirement Non-Fungsional

| ID | Requirement | Target |
| --- | --- | --- |
| NFR-1 | CPU idle wall statis 1080p | ≤ 2% dari 1 core |
| NFR-2 | CPU video 1080p60 dengan HW decode | ≤ 8% dari 1 core |
| NFR-3 | GPU time per frame 1080p | ≤ 4 ms (video), ≤ 2 ms (shader sederhana) |
| NFR-4 | Private working set daemon 1 monitor (tanpa halaman shared dari GPU/swapchain) | ≤ 150 MB |
| NFR-4b | Resident working set daemon 1 monitor (inkl. GPU/swapchain, informasi saja) | ≤ 200 MB |
| NFR-5 | Waktu start sampai frame pertama | ≤ 500 ms (SSD, wallpaper statis) |
| NFR-6 | Ukuran installer | ≤ 25 MB tanpa ffmpeg bundled; ≤ 60 MB dengan (build rilis Windows `video-ffmpeg` + DLL FFmpeg bundled, terukur 51,6 MB) |
| NFR-7 | Crash-free session | ≥ 99.5% |
| NFR-8 | Privilege | Tidak pernah butuh admin/root; tidak memasang service sistem |
| NFR-9 | Privasi | Tidak ada network call tanpa opt-in eksplisit; library tidak pernah diunggah |
| NFR-10 | Determinisme | Render loop tidak boleh memakai `sleep` tetap; pacing dari `Instant`/vblank |
| NFR-11 | Observability | `tracing` terstruktur, rotasi log 5×2 MB, `RUST_LOG` didukung |
| NFR-12 | Aksesibilitas config | Config TOML forward-compatible: field tak dikenal tidak menyebabkan crash |
| NFR-13 | Portabilitas build | `cargo check` untuk ketiga target platform di CI (Windows, Linux X11, Linux Wayland) |

---

## 7. Matriks Platform

| Platform | Shell/Compositor | Status target | Keterangan |
| --- | --- | --- | --- |
| Windows 10 21H2+ | Explorer | **v1.0 (primary)** | WorkerW attach; DX12 |
| Windows 11 22H2+ | Explorer | **v1.0 (primary)** | Sama; uji khusus perubahan shell 11 |
| Linux | X11 (KDE, XFCE, i3, GNOME X11) | **v1.0** | desktop-type window |
| Linux | wlroots: Sway, Hyprland, labwc, Wayfire | **v1.0** | layer-shell background |
| Linux | GNOME Wayland | v1.x (P1) | butuh ekstensi Shell |
| Linux | KDE Plasma Wayland | v1.x (P1) | QML wallpaper plugin |
| Linux | Compositor lain (Weston, COSMIC) | P2 | sesuai permintaan komunitas |
| macOS | — | P2 / tidak dijanjikan | abstraksi disiapkan, bukan komitmen |

---

## 8. Arsitektur Teknis (ringkas)

Dua proses, satu workspace Cargo:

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

Prinsip arsitektur:

1. **`lwe-core` tidak tahu OS.** Semua tipe OS-spesifik di balik trait di `lwe-platform`.
2. **Satu `Surface` per monitor**, dimiliki oleh backend platform, dirender oleh `lwe-render`.
3. **Decode di thread worker**, hasil masuk ke render thread lewat bounded channel (drop frame tertua, jangan block).
4. **Config adalah satu-satunya sumber kebenaran.** State runtime (pause, wallpaper aktif) tidak dipersist kecuali diminta user.
5. **Semua loop bisa dibatalkan** lewat `CancellationToken`; shutdown bersih ≤ 200 ms.

Keputusan teknologi yang sudah diambil (detail di ADR):

| Area | Pilihan | Alasan |
| --- | --- | --- |
| GPU | `wgpu` | satu API untuk DX12 & Vulkan, WGSL untuk shader konten |
| Window/native | `windows` crate + `raw-window-handle`; `winit` hanya untuk client X11/Wayland | parenting HWND butuh kontrol penuh |
| Video | `ffmpeg-next` (system libs) dengan feature `video-ffmpeg`, opsional static | decoder lengkap, HW accel path jelas; tidak dipaksa untuk build minimal |
| Config | `serde` + `toml` | stabil, mudah di-diff |
| Error | `thiserror` di library, `anyhow` di binary | batas proses jelas |
| Async | `tokio` hanya untuk IPC & watcher; render thread sinkron | hindari overhead di hot path |
| Logging | `tracing` + `tracing-subscriber` | terstruktur, murah |

### Model config (contoh)

```toml
[general]
pause_on_fullscreen = true
pause_on_battery_below = 20
crossfade_ms = 400
library = ["~/Pictures/Wallpapers"]

[monitor."DEL41A2:0x0A1B"]
wallpaper = "video:aurora.mp4"
fit = "cover"

[monitor."GSM5B7F:0x1C2D"]
wallpaper = "shader:plasma.wgsl"
fit = "stretch"

[default]
wallpaper = "image:fallback.jpg"
```

---

## 9. Risiko & Mitigasi

| Risiko | Dampak | Prob. | Mitigasi |
| --- | --- | --- | --- |
| Fragmentasi Wayland: tidak ada API wallpaper global | Fitur Linux tidak merata | Tinggi | Layer-shell dulu (cakupan wlroots besar), GNOME/KDE via plugin, matriks dukungan didokumentasikan; `lwe doctor` memberi pesan jelas |
| `WorkerW` berubah antar build Windows | Wallpaper hilang setelah update | Sedang | Watchdog re-attach, fallback ke `Progman` child, test matrix Win10/11 di CI manual |
| Kompatibilitas surface `wgpu` pada HWND yang di-parent | Layar hitam di driver tertentu | Sedang | Uji di Intel/NVIDIA/AMD; fallback ke DirectComposition path; telemetry opt-in |
| ffmpeg: linking, lisensi LGPL, ukuran build | Distribusi tersendat | Sedang | Feature flag default ke system libs; dokumentasi lisensi; build CI dengan static build opsional |
| CI tanpa GPU | Regresi render tak terdeteksi | Tinggi | Headless test dengan lavapipe (Vulkan software), golden-image test untuk shader, manual QA matrix per rilis |
| Scope creep (web wallpaper, marketplace) | v1.0 mundur | Tinggi | Non-goals eksplisit; semua P2 butuh persetujuan maintainer |
| Konsumsi baterai lebih buruk dari klaim | Kehilangan kepercayaan | Sedang | Benchmark otomatis di laptop referensi; power rules default agresif |

---

## 10. Pertanyaan Terbuka

1. **GUI stack**: Tauri (web UI) vs `egui` (native, kecil) vs UI native per platform? Keputusan dibutuhkan sebelum M3.
2. **Format paket konten**: `.lwe` (zip, lihat ADR-0011) cukup, atau perlu registry/versi + dependency?
3. **Lock screen** masuk v1.0 atau v1.1? (Saat ini P2.)
4. **Telemetri**: hanya crash opt-in, atau metrik performa anonim opt-in?
5. **Lisensi proyek**: MIT/Apache-2.0 dual (disarankan) vs MPL-2.0?
6. Apakah video H.265 wajib di v1.0 (paten, dukungan decoder bervariasi)?

---

## 11. Kriteria Rilis v1.0

- [ ] Semua FR P0 dan NFR-1..NFR-12 lulus di Windows 10, Windows 11, X11, dan minimal 2 compositor wlroots.
- [ ] `lwe doctor` lulus di mesin bersih tanpa langkah manual.
- [ ] Tidak ada memory leak > 5 MB/jam pada soak test 8 jam (video loop).
- [ ] Installer Windows dan paket Linux tersedia; uninstall bersih (tidak menyisakan autostart).
- [ ] Dokumentasi: quickstart, config reference, matriks platform, troubleshooting.
- [ ] Benchmark suite dijalankan dan hasilnya dipublikasikan di `docs/benchmarks.md`.
- [ ] Tidak ada crash terbuka severity tinggi selama 7 hari beta.
