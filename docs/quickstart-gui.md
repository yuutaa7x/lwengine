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

- **Library** — tambah/hapus folder library (folder picker native), scan ulang,
  dan grid thumbnail 128px. Semua format (PNG/JPEG/WebP, video, AVIF) di-decode
  lewat `lwe-media`; build/rilis dengan `video-ffmpeg` melakukannya in-process
  dengan DLL FFmpeg yang dibundel, sedangkan build default memakai
  `ffmpeg`/`ffprobe` eksternal (placeholder bila decoder tidak ada).
  Klik tile untuk memilih, lalu **Apply to all monitors** atau **Apply to selected
  monitor**. Tombol **Delete file…** menghapus file terpilih dari disk setelah
  konfirmasi (assignment yang menunjuk file itu ikut dibersihkan).
- **Monitors** — pilih target monitor, assign wallpaper terpilih, atau clear
  assignment per monitor / default.
- **Power & Media** — ubah `pause_on_fullscreen`, `pause_on_battery_below`,
  `crossfade_ms`, `max_height`, dan `hw_decode`. **Save & Reload** menulis `config.toml` lewat
  `toml_edit` (komentar dan field tak dikenal dipertahankan) lalu mengirim
  `Reload` ke daemon.
- **Status** — status daemon, adapter, uptime, jumlah wallpaper, frame drop,
  waktu frame GPU, dan path config.

## Drag-and-drop

Drop file gambar/video ke jendela GUI untuk langsung meng-assign-nya ke target
terpilih (default: semua monitor), atau drop folder untuk menambahkannya ke
library.

## Tampilan

Jendela memakai gaya Fluent (ala Settings Windows 11): sidebar navigasi di kiri
dan kartu-kartu di halaman kanan. Tema awal mengikuti pengaturan Windows
(terang/gelap), dan bisa diganti sementara lewat switch **Dark mode** di sidebar.
Switch **Windows accent** memakai warna aksen Windows untuk tombol dan aksen UI.
Tombol hamburger di atas sidebar menciutkan sidebar menjadi ikon saja (label
muncul sebagai tooltip saat hover); saat diciutkan switch tema disembunyikan.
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
