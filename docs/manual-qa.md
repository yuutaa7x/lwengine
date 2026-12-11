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
- [ ] Desktop attach: wallpaper di belakang ikon, tidak muncul di Alt+Tab dan
      taskbar. *(M1)*
- [ ] Kill + restart `explorer.exe` 10x → wallpaper kembali ≤ 2 detik. *(M1)*
- [ ] Hot-plug monitor dan ubah resolusi → surface mengikuti. *(M1)*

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
