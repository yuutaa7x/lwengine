# Quickstart — Windows

Panduan singkat memakai `lwe` untuk mengendalikan `lwed` di Windows 10/11.
Halaman ini hanya memuat perintah yang sudah ada di `lwe --help`; detail
konfigurasi ada di `docs/config-reference.md`.

## Prasyarat

- Build `lwed.exe` dan `lwe.exe` dari commit yang sama (IPC-nya berversi).
- Video butuh `ffmpeg` dan `ffprobe` di `PATH` (ADR-0005). Gambar dan shader
  tidak butuh tool eksternal.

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
| `lwe clear --monitor <id>` / `lwe clear --all` | Hapus assignment monitor tersebut / default. |
| `lwe library add <path>` | Tambah folder ke `[general] library`. Folder harus ada dan berupa direktori. |
| `lwe library remove <path>` | Hapus folder dari library. |
| `lwe library list [--json]` | Daftar folder library dan apakah foldernya masih ada. |
| `lwe library scan [--json]` | Hitung file media yang didukung (PNG/JPEG/WebP, MP4/MOV/WebM) di setiap folder. |
| `lwe pause` / `lwe resume` | Hentikan / lanjutkan render tanpa mengubah config. |
| `lwe reload` | Baca ulang `config.toml` dari disk. |
| `lwe config path` / `show` / `validate` | Lokasi config, isi efektif, dan validasi. |
| `lwe doctor [--json]` | Diagnosa instalasi; exit non-zero kalau ada check yang gagal. |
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
- `folder ... does not exist` — path salah atau drive belum ter-mount.
- `wallpaper ... not found` — cek `lwe library list`, lalu pakai path absolut.
