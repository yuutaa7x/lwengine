# Quickstart: GUI Application (lwe-gui)

GUI aplikasi LWEngine (eframe/egui) untuk mengatur wallpaper di atas daemon `lwed`.

## Menjalankan

Build dan jalankan GUI:

```bash
cargo run -p lwe-gui
```

GUI akan otomatis menjalankan `lwed` jika daemon belum berjalan (binary `lwed`
dicari di folder yang sama dengan `lwe-gui`). Untuk mulai tersembunyi di tray:

```bash
cargo run -p lwe-gui -- --minimized
```

Menutup jendela hanya menyembunyikannya ke tray; wallpaper tetap dirender.
Pilih **Exit** di menu tray untuk keluar.

## Tab

- **Library** — grid thumbnail 128px dan section **Duplicate videos**. Semua
  format (PNG/JPEG/WebP, video, AVIF) di-decode lewat `lwe-media`; build/rilis
  dengan `video-ffmpeg` melakukannya in-process dengan DLL FFmpeg yang dibundel,
  sedangkan build default memakai `ffmpeg`/`ffprobe` eksternal (placeholder bila
  decoder tidak ada). Klik tile untuk memilih: panel kanan muncul dari kanan
  dengan tombol **Apply…** (popup pilih fit dan target semua/satu monitor),
  **Compress & resize** (resolusi bebas, checkbox **Maintain aspect ratio**,
  hasil di-crop tengah tanpa black bar), **Clear all wallpapers**, dan
  **Delete file…** (hapus dari disk setelah konfirmasi).
- **Settings** — **Appearance** (Dark mode, Windows accent), **Library
  folders** (Add folder, Scan, Remove), **Monitors** (target drag-and-drop,
  assign/clear per monitor atau default), dan **Power & Media**
  (`pause_on_fullscreen`, `pause_on_battery_below`, `crossfade_ms`,
  `max_height`, `hw_decode`, update opt-in). **Save & Reload** menulis
  `config.toml` lewat `toml_edit` lalu mengirim `Reload` ke daemon.
- **Status** — status daemon, adapter, uptime, jumlah wallpaper, frame drop,
  waktu frame GPU, dan path config.

## Drag-and-drop

Drop file gambar/video ke jendela GUI untuk langsung meng-assign-nya ke target
terpilih (default: semua monitor), atau drop folder untuk menambahkannya ke
library.

## Tampilan

Jendela memakai gaya Fluent (ala Settings Windows 11): sidebar navigasi di kiri
dan kartu-kartu di halaman kanan. Tema awal mengikuti pengaturan Windows
(terang/gelap), dan bisa diganti sementara lewat switch **Dark mode** di
**Settings > Appearance**. Switch **Windows accent** memakai warna aksen Windows
untuk tombol dan aksen UI. Tombol hamburger di atas sidebar menciutkan sidebar
menjadi ikon saja (label muncul sebagai tooltip saat hover); tombol Refresh dan
Pause/Resume tetap sejajar kiri ke kanan.
Perpindahan halaman beranimasi fade/slide dan sidebar beranimasi saat
menciut/membuka.

Teks UI memakai font SF Pro Rounded (Regular dan Semibold) yang dibundel di
dalam binary `lwe-gui`; glyph yang tidak tersedia jatuh ke font bawaan egui dan
path memakai font monospace sistem.

## Tray icon

Menu klik kanan tray:

- **Show window** — menampilkan jendela lagi, juga dari keadaan minimize
- **Status** — baris status daemon (`Wallpaper running` / `Wallpaper paused` /
  `lwed offline`)
- **Pause wallpaper** / **Resume wallpaper** — aktif sesuai status daemon
  (nonaktif saat daemon offline)
- **Open config** / **Open config folder** — membuka `config.toml` atau
  foldernya; memakai path default bila daemon belum menjawab
- **Exit** — keluar dari GUI dan menghapus ikon tray

Klik kiri atau klik ganda pada ikon tray juga menampilkan jendela. Semua aksi
tray tetap berfungsi saat jendela sedang tersembunyi di tray, dan `lwe-gui
--minimized` tetap tersembunyi setelah frame pertamanya.

## Catatan

- Tray interactions, native folder picker, dan OS drag-and-drop masih perlu QA
  manual (lihat `docs/manual-qa.md`).
- Thumbnail grid dibatasi 400 file dan kedalaman folder 4.
