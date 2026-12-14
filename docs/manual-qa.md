# Manual QA

Checklist untuk hal yang tidak bisa diverifikasi CI (tidak ada desktop, GPU,
atau shell di runner). Setiap hasil harus dicatat bersama hardware dan versi OS.

## Format catatan

```
Tanggal:
Commit:
OS + build:
GPU + driver:
Compositor/DE (Linux):
Hasil: PASS / FAIL / SKIP (+ catatan)
```

---

## Umum (semua platform)

- [ ] `lwe doctor` selesai < 1 detik dan tidak membuat file sampah.
- [ ] `lwe config validate` menerima config contoh di README.
- [ ] Config dengan field tak dikenal tetap valid; config dengan `fps_cap = 0`
      ditolak dengan pesan yang menyebut `general.fps_cap`.
- [ ] `lwed` tanpa config berjalan memakai default dan menulis log.
- [ ] `lwed` dua kali bersamaan → instance kedua gagal dengan pesan jelas
      (Windows: `AddrInUse` dari named pipe; Linux: socket sudah dipakai).
- [ ] Ctrl+C pada `lwed` → proses berhenti < 1 detik, endpoint IPC hilang.
- [ ] `lwe ping`, `status`, `list`, `logs` berfungsi saat daemon hidup.
- [ ] `lwe ping` saat daemon mati → exit code non-zero dan pesan "is the daemon
      running?".

## Windows

Target: Windows 10 21H2+ dan Windows 11 22H2+.

- [ ] Build MSVC dengan Visual Studio Build Tools (jalur resmi).
- [ ] Build GNU (`rustup default stable-x86_64-pc-windows-gnu`) juga lolos
      `cargo test --workspace` (didukung sebagai jalur alternatif).
- [ ] `cargo run -p lwe-render --example gradient` membuka window 1280x720,
      gradient bergerak, Escape menutup, tidak ada error di stderr.
- [ ] Autostart per-user tidak memunculkan prompt UAC. *(M3)*
- [x] Desktop attach: wallpaper di belakang ikon, tidak muncul di Alt+Tab dan
      taskbar. *(M1 — lihat catatan 2026-12-12)*
- [x] Kill + restart `explorer.exe` 10x → wallpaper kembali ≤ 2 detik. *(M1 —
      7 restart terverifikasi, bukan 10)*
- [ ] Hot-plug monitor dan ubah resolusi → surface mengikuti. *(M1 — belum diuji,
      mesin uji hanya 1 monitor)*

### Catatan M1 — 2026-12-12

```
Tanggal: 2026-12-12
Commit: (M1, belum di-commit saat uji)
OS + build: Windows 11 build 26100 (24H2), shell Explorer
GPU + driver: AMD Radeon(TM) Graphics (iGPU), adapter Vulkan + Dx12
Hasil: PASS untuk attach, re-attach, kontrol runtime; SKIP untuk multi-monitor
```

- `lwed` menempel ke `WorkerW` monitor `\\.\DISPLAY1`, wallpaper tampil di
  belakang window; tidak muncul di Alt+Tab/taskbar.
- Adapter Vulkan tidak bisa present ke `HWND` child; rebind otomatis ke Dx12
  berhasil (log: `GPU rebound ... backend=Dx12`).
- Restart `explorer.exe` 7x: `desktop shell restarted` terdeteksi ≤ 0.5 s,
  re-attach dengan backoff 250 ms → 2 s, wallpaper kembali tanpa panic dan tanpa
  window yatim. Sebelum perbaikan, daemon panic (`Surface::configure: Invalid
  surface`) dan tidak pernah re-attach — lihat ADR-0004.
- `lwe set`, `pause`, `resume`, `reload`, `status --json` diuji manual.
- **Catatan lingkungan:** setelah uninstall shell replacement pihak ketiga,
  taskbar baru muncul lagi setelah proses `sihost`/`ShellHost`/
  `StartMenuExperienceHost`/`SearchHost` lama dimatikan dan `explorer.exe`
  dijalankan ulang. Ini masalah Explorer, bukan LWEngine.
- `Winlogon\AutoRestartShell` hanya dibaca saat logon, jadi restart otomatis
  Explorer saat sesi berjalan tidak terjadi; uji re-attach harus menyalakan
  ulang `explorer.exe` secara manual.

## Windows — video & auto-downscale (M2)

Prasyarat: `ffmpeg` dan `ffprobe` ada di `PATH` (atau set `LWE_FFMPEG` /
`LWE_FFPROBE`).

- [ ] `lwe set video:<file.mp4> --all` → log `video started ... size=(W, H) fps=...`
      dan desktop menampilkan video yang bergerak.
- [ ] Loop: setelah durasi habis, gambar menyambung tanpa layar hitam.
- [ ] `[media] max_height = 720` di config → log menampilkan tinggi 720 untuk
      sumber 4K, dan video tetap proporsional (tidak gepeng).
- [ ] Video tampil **di belakang ikon** tapi **di atas** wallpaper Windows.
      Cek dengan `Get-ChildItem` z-order: `SHELLDLL_DefView`, lalu window
      `LWEngineWallpaper`, lalu `WorkerW`. Kalau window kita berada di bawah
      `WorkerW`, wallpaper Windows akan menutupinya.
- [ ] Ganti ke wallpaper lain saat video berjalan → proses `ffmpeg` lama berhenti
      (tidak ada `ffmpeg.exe` yatim di Task Manager).
- [ ] File rusak/DRM → log `video decode failed`, daemon tetap hidup.
- [ ] Tanpa FFmpeg: `lwe set video:...` gagal dengan pesan yang menyebut FFmpeg,
      `image:` dan `shader:` tetap bekerja.

### Jalur zero-copy D3D12 (`--features video-ffmpeg`, build `--release`)

Target NFR-2: CPU ≤ 8% satu core untuk 1080p60 dengan HW decode.

- [ ] Build: `cargo build --release -p lwe-daemon --features video-ffmpeg`
      (butuh FFmpeg dev libs + clang, lihat AGENTS.md §11).
- [ ] Log berisi `hwaccel="d3d12va"` dan tidak ada warning
      `shared decode failed; falling back to CPU NV12`.
- [ ] Ukur CPU: jalankan `lwed`, lalu bandingkan `TotalProcessorTime` proses
      `lwed` dua kali dengan jeda 10–20 detik; selisih/durasi × 100 harus
      ≤ 8 untuk sumber 1080p60. Tidak boleh ada proses `ffmpeg.exe` yang jalan.
- [ ] `lwe status` → `frame drops` tetap kecil setelah 60 detik (tidak naik
      terus).
- [ ] Ganti wallpaper saat video berjalan → decoder lama berhenti, log tidak
      menampilkan error import tekstur.
- [ ] Wallpaper gambar statis tidak memakai GPU: Task Manager → tab Details →
      kolom "GPU" untuk `lwed` = 0 MB (atau ~0%), dan log tidak berisi
      `GPU device created`. Setelah video diganti gambar, log berisi
      `released the GPU device; no content needs it`.
- [ ] Gambar statis tampil sebagai wallpaper desktop Windows (ikon tetap di
      atas), tajam saat di-downscale (`[media] max_height`). Di Windows 11
      24H2 wallpaper desktop dilukis lapisan komposisi di atas jendela GDI,
      jadi jalur ini memakai API wallpaper OS (ADR-0007), bukan melukis
      jendela.
- [ ] Ganti ke video lalu kembali ke gambar → wallpaper lama dipulihkan lalu
      diganti gambar baru. `lwe clear --all` memulihkan wallpaper pengguna.
- [ ] Hentikan `lwed` dengan Ctrl+C → wallpaper pengguna kembali dan
      `wallpaper-backup.txt` di cache directory hilang. Setelah `taskkill /F`,
      start berikutnya memulihkan wallpaper lewat file itu (log:
      `restored the desktop wallpaper from the last run`).

## Linux — X11

Target: KDE X11, XFCE, i3.

- [ ] `cargo test --workspace` hijau (butuh `libwayland-dev`, `libxkbcommon-dev`
      hanya untuk build `winit`).
- [ ] `cargo run -p lwe-render --example gradient` membuka window dan render.
- [ ] Wallpaper bertipe desktop: di belakang ikon, tidak muncul di taskbar/pager,
      tetap saat ganti workspace. *(M4)*
- [ ] `_NET_WM_WINDOW_TYPE_DESKTOP` dan `_NET_WM_STATE_BELOW` terpasang
      (verifikasi dengan `xprop`). *(M4)*
- [ ] XWayland terdeteksi dan diberi peringatan keterbatasan. *(M4)*

## Linux — Wayland (wlroots)

Target: Sway, Hyprland, labwc, Wayfire.

- [ ] Layer surface `background` muncul di semua output, tidak menangkap input.
- [ ] Output hot-plug → surface baru ≤ 2 detik. *(M5)*
- [ ] Compositor tanpa `wlr-layer-shell` → `lwe doctor` memberi pesan jelas,
      bukan crash. *(M5)*

## Regresi yang wajib dicek setiap rilis

- [ ] Memory: 8 jam soak, pertumbuhan RSS < 5 MB. *(M6)*
- [ ] CPU idle wallpaper statis ≤ 2% (1 core) di mesin referensi. *(M6)*
- [ ] Uninstall menghapus autostart dan tidak menyisakan proses. *(M3)*
