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
  `max_height`, dan `hw_decode`. **Save & Reload** menulis `config.toml` lewat
  `toml_edit` (komentar dan field tak dikenal dipertahankan) lalu mengirim
  `Reload` ke daemon.
- **Status** — status daemon, adapter, uptime, jumlah wallpaper, frame drop,
  waktu frame GPU, dan path config.

## Drag-and-drop

Drop file gambar/video ke jendela GUI untuk langsung meng-assign-nya ke target
terpilih (default: semua monitor), atau drop folder untuk menambahkannya ke
library.

## Tray icon

Menu klik kanan tray:

- **Show window**
- **Pause** / **Resume**
- **Open config** / **Open config folder**
- **Exit**

## Catatan

- Tray interactions, native folder picker, dan OS drag-and-drop masih perlu QA
  manual (lihat `docs/manual-qa.md`).
- Thumbnail grid dibatasi 400 file dan kedalaman folder 4.
