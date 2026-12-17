# Quickstart — Windows

Panduan singkat memakai `lwe` untuk mengendalikan `lwed` di Windows 10/11.
Halaman ini hanya memuat perintah yang sudah ada di `lwe --help`; detail
konfigurasi ada di `docs/config-reference.md`.

## Prasyarat

- Build `lwed.exe`, `lwe.exe`, dan `lwe-gui.exe` dari commit yang sama
  (IPC-nya berversi).
- Rilis Windows dibangun dengan `--features video-ffmpeg` dan membundel DLL
  FFmpeg, jadi video dan AVIF (termasuk thumbnail GUI) jalan tanpa
  `ffmpeg.exe`/`ffprobe.exe` eksternal. Build source default tanpa fitur itu
  membutuhkan `ffmpeg` dan `ffprobe` di `PATH` (ADR-0005/ADR-0006); gambar
  PNG/JPEG/WebP dan shader tidak butuh tool eksternal.

## Menjalankan daemon

```powershell
lwed --verbose          # log ke console dan ke folder log per-user
lwe doctor              # cek config, folder library, dan status daemon
```

## Perintah

| Perintah | Fungsi |
| --- | --- |
| `lwe ping` | Cek apakah `lwed` hidup dan protokolnya cocok. |
| `lwe status [--json]` | Uptime, backend, jumlah monitor, jumlah wallpaper yang ter-assign/ter-render, status pause. |
| `lwe list` | Daftar monitor beserta stable ID, resolusi, skala, dan refresh rate. |
| `lwe set <spec> --monitor <id> [--fit cover\|contain\|stretch\|center]` | Pasang wallpaper pada satu monitor. `<spec>` = `image:<file>`, `video:<file>`, atau `shader:<file\|plasma>`. |
| `lwe set <spec> --all` | Pasang wallpaper default untuk monitor yang tidak punya assignment. |
| `lwe get [--monitor <id>]` | Tampilkan assignment efektif (monitor menang atas default; entry tanpa wallpaper = opt-out). |
| `lwe clear --monitor <id>` / `lwe clear --all` | Hapus assignment monitor tersebut / default. |
| `lwe library add <path>` | Tambah folder ke `[general] library`. Folder harus ada dan berupa direktori. |
| `lwe library remove <path>` | Hapus folder dari library. |
| `lwe library list [--json]` | Daftar folder library dan apakah foldernya masih ada. |
| `lwe library scan [--json]` | Hitung file media yang didukung (PNG/JPEG/WebP, MP4/MOV/WebM) di setiap folder. |
| `lwe pause` / `lwe resume` | Hentikan / lanjutkan render tanpa mengubah config. Pause otomatis ikut aturan `[general]` (fullscreen, sesi terkunci, layar mati, battery). |
| `lwe autostart on\|off\|status` | Jalankan LWEngine saat login (Run key per-user, tanpa admin). `on` memakai `lwe-gui.exe --minimized` bila ada di folder yang sama dengan `lwe.exe` (GUI mulai di tray dan menyalakan `lwed`), atau `lwed.exe` bila GUI tidak ada. |
| `lwe reload` | Baca ulang `config.toml` dari disk. |
| `lwe config path` / `show` / `validate` | Lokasi config, isi efektif, dan validasi. |
| `lwe doctor [--json]` | Diagnosa instalasi: config, library, izin tulis, ffmpeg, daemon, adapter GPU, compositor, status attach; exit non-zero kalau ada check yang gagal. |
| `lwe logs [--tail N]` | Cetak ekor file log terbaru. |

Semua perintah menerima `--json` untuk output yang bisa diparse.

## Contoh: memakai folder library

```powershell
lwe library add "D:\Wallpapers"
lwe library scan                 # hitung kandidat media
lwe set image:D:\Wallpapers\aurora.jpg --all
lwe status                       # pastikan "rendering" bertambah
```

Watcher di daemon memantau folder library (debounce 500 ms) dan membangun ulang
index di cache dir (`library.json`), jadi file baru atau terhapus ikut terbaca
tanpa `lwe library scan`. Kalau watcher gagal start (mis. batas watch OS),
daemon tetap jalan dan scan manual dipakai.

## Kalau ada masalah

- `lwe: failed to reach lwed; is the daemon running?` — jalankan `lwed`.
- `lwe autostart on` gagal `lwed.exe not found next to lwe` — letakkan `lwed.exe`, `lwe.exe`, dan `lwe-gui.exe` dalam satu folder, atau pakai installer/portable ZIP.

## Packaging (FR-7.1)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-windows.ps1
```

Skrip membangun portable ZIP di `target\package\` dan, kalau Inno Setup 6
(`ISCC.exe`) terpasang, membuat installer EXE per-user dari
`packaging\windows\lwengine.iss` (tanpa UAC; install ke
`%LOCALAPPDATA%\Programs\LWEngine`; autostart opsional lewat HKCU Run dengan
`lwe-gui.exe --minimized`). Rilis Windows default dibangun dengan
`--features video-ffmpeg` dan membundel DLL FFmpeg, jadi installer dan portable
ZIP bisa dipakai tanpa `ffmpeg.exe` eksternal. Kedua artefak membawa
`CHANGELOG.md`, dan skrip menulis `SHA256SUMS.txt` di `target\package\`.

Verifikasi unduhan (PowerShell):

```powershell
Get-FileHash -Algorithm SHA256 .\LWEngine-0.1.0-windows-x64-setup.exe
# bandingkan dengan baris di SHA256SUMS.txt
```

Portable ZIP dan installer EXE sudah diverifikasi di mesin uji (install silent,
uninstall bersih; lihat `docs/manual-qa.md`). Masalah bisa dilaporkan lewat
issue template di `.github/ISSUE_TEMPLATE/`.
- `folder ... does not exist` — path salah atau drive belum ter-mount.
- `wallpaper ... not found` — cek `lwe library list`, lalu pakai path absolut.

## Troubleshooting WorkerW (Windows)

### Wallpaper tidak menempel di desktop

- **Gejala:** Wallpaper muncul sebagai window biasa, bukan di belakang ikon desktop
- **Penyebab:** Parent window (`WorkerW`) tidak ditemukan atau salah
- **Solusi:**
  1. Restart `lwed` — daemon akan otomatis menemukan `WorkerW` yang benar
  2. Pastikan `explorer.exe` berjalan — `WorkerW` hanya ada saat shell aktif
  3. Jika masalah berlanjut, restart `explorer.exe` (bukan `lwed`)

### Wallpaper hilang setelah explorer restart

- **Gejala:** Wallpaper menghilang setelah `explorer.exe` restart
- **Penyebab:** `WorkerW` yang dipakai oleh daemon sudah tidak ada
- **Solusi:**
  1. Daemon akan otomatis mendeteksi shell restart (event `ShellRestarted`)
  2. Re-attach dengan backoff 250ms → 2s
  3. Jika tidak kembali setelah 10 detik, restart `lwed`

### Wallpaper tidak muncul di Alt+Tab / taskbar

- **Gejala:** Wallpaper muncul sebagai window biasa di Alt+Tab
- **Penyebab:** Gaya window salah (caption, taskbar)
- **Solusi:**
  - Pastikan `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` digunakan
  - Jangan panggil `SetForegroundWindow` pada window wallpaper
  - Verifikasi dengan `lwe status --json` — cek field `backend`

### Wallpaper hilang setelah toggle "Show desktop icons"

- **Gejala:** Wallpaper hilang saat ikon desktop disembunyikan/ditampilkan lagi
- **Penyebab:** Explorer membuat ulang `WorkerW` saat toggle
- **Solusi:**
  1. Daemon mendeteksi `ShellRestarted` dan menempel ulang otomatis (backoff 250 ms → 2 s)
  2. Tunggu beberapa detik; kalau belum kembali, cek `lwe logs`
  3. Restart `lwed` bila perlu

### Gambar diam tidak muncul di Windows 11 24H2

- **Gejala:** Video/shader tampil, tetapi gambar diam tidak terlihat di belakang ikon
- **Penyebab:** Windows 11 24H2 menggambar wallpaper desktop di lapisan komposisi di atas window GDI
- **Solusi:**
  - Ini perilaku yang diharapkan: gambar diam diserahkan ke wallpaper desktop OS (ADR-0007), jadi tetap tampil di belakang ikon
  - `fit` tidak berlaku untuk gambar diam; Windows memakai gaya wallpaper milik user
  - Saat `lwed` berhenti atau konten berganti, wallpaper desktop yang aktif sebelum `lwed` start dikembalikan

### DPI awareness / render blurry

- **Gejala:** Wallpaper blurry di monitor DPI tinggi
- **Penyebab:** Manifest `PerMonitorV2` sudah ada di build rilis, tetapi multi-monitor mixed-DPI belum diuji di mesin uji
- **Solusi:**
  - Pastikan memakai build terbaru (`lwe doctor` menampilkan versi)
  - Sementara, set monitor scale = 1.0x (100%) di Windows Settings
  - Laporkan konfigurasi monitor/DPI saat membuka issue

### Wallpaper tidak kembali setelah lock screen

- **Gejala:** Wallpaper tidak tampil kembali setelah unlock
- **Penyebab:** Event `SessionUnlocked` tidak terproses
- **Solusi:**
  1. Cek log dengan `lwe logs` untuk error event
  2. Restart `lwed` jika diperlukan
