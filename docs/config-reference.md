# Referensi Konfigurasi

Semua pengaturan LWEngine ada di satu file TOML. Daemon membaca ulang file ini
saat berubah (`lwe reload` atau simpan dari GUI), jadi perubahan assignment dan
pengaturan umum tidak butuh restart.

## Lokasi file

| Platform | Path |
| --- | --- |
| Windows | `%APPDATA%\LWEngine\config.toml` |
| Linux | `~/.config/lwengine/config.toml` |

Cek path pastinya dengan `lwe config path`. File yang belum ada dianggap memakai
nilai default. `lwe config show` menampilkan isi efektif setelah default
diterapkan, dan `lwe config validate` memeriksa file tanpa menjalankan daemon.

## Aturan kompatibilitas

- Field yang tidak dikenal **tidak** membuat daemon gagal start (aman untuk versi
  lama/maju).
- Nilai yang tidak valid gagal dengan pesan yang menyebut path-nya, mis.
  `monitor."DEL41A2:0x0A1B".fit`.
- `Config::default()` selalu valid.
- File ditulis oleh `lwe set`/`lwe library` dan GUI. Komentar dan field yang
  tidak dikenal dipertahankan saat GUI menyimpan perubahan.

## Contoh lengkap

```toml
[general]
pause_on_fullscreen = true
pause_on_battery_below = 20
crossfade_ms = 400
library = ["D:\\Wallpapers", "C:\\Users\\me\\Pictures\\Wallpapers"]

[media]
max_height = 0
hw_decode = "auto"

# ID monitor stabil: hash EDID + connector, bukan index.
[monitor."DEL41A2:0x0A1B"]
wallpaper = "video:aurora.mp4"
fit = "cover"
playlist = ["video:aurora.mp4", "image:night.jpg"]
playlist_interval_secs = 60
playlist_order = "sequential"

[monitor."GSM5B7F:0x1C2D"]
wallpaper = "shader:plasma.wgsl"
fit = "stretch"

[default]
wallpaper = "image:fallback.jpg"
```

## `[general]`

| Field | Tipe | Default | Keterangan |
| --- | --- | --- | --- |
| `pause_on_fullscreen` | bool | `true` | Pause render saat ada aplikasi fullscreen aktif (FR-6.2). |
| `pause_on_battery_below` | integer 0–100 | `20` | Pause saat memakai baterai dan persentase di bawah nilai ini. `0` mematikan aturan baterai (FR-6.4). |
| `crossfade_ms` | integer 0–10000 | `400` | Durasi crossfade antar wallpaper/playlist dalam milidetik. `0` = potong langsung (FR-1.6). |
| `frame_tap` | bool | `false` | Mengaktifkan cross-process frame tap (ADR-0012, mis. untuk WacOS). Default mati agar tidak membuat device D3D11 tambahan atau copy GPU tiap frame. |
| `library` | array path | `[]` | Folder yang dipantau untuk wallpaper (FR-1.3). Folder harus ada saat ditambahkan lewat `lwe library add`. |

## `[media]`

| Field | Tipe | Default | Keterangan |
| --- | --- | --- | --- |
| `max_height` | integer 0 atau 240–8192 | `0` | Tinggi maksimum hasil decode gambar/video (FR-2.9). `0` = setinggi monitor. Nilai di antara 1 dan 239 ditolak. |
| `hw_decode` | `"auto"` \| `"off"` | `"auto"` | `auto` mencoba decoder GPU (D3D11VA/D3D12VA) lalu jatuh ke software bila file/driver tidak mendukung. `off` selalu decode di CPU. |

## `[updates]`

Pengaturan kanal pembaruan opsional (opt-in, lihat ADR-0013). Default tidak melakukan koneksi jaringan apa pun (NFR-9).

| Field | Tipe | Default | Keterangan |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | Mengizinkan pengecekan pembaruan eksplisit saat `true`. |
| `channel` | `"stable"` \| `"beta"` | `"stable"` | Kanal rilis yang diikuti saat `enabled = true`. |

## `[monitor."<ID>"]`

Satu tabel per monitor. ID monitor stabil (hash EDID + connector), bukan index;
ambil dengan `lwe list`. Monitor tanpa entri memakai `[default]`.

| Field | Tipe | Default | Keterangan |
| --- | --- | --- | --- |
| `wallpaper` | spec | tidak ada | Wallpaper tunggal untuk monitor ini. |
| `fit` | `"cover"` \| `"contain"` \| `"stretch"` \| `"center"` | `"cover"` | Cara konten diskalakan ke monitor (FR-1.4). Tidak berlaku untuk gambar diam di Windows karena digambar oleh desktop OS. |
| `playlist` | array spec | `[]` | Daftar wallpaper yang diputar bergiliran (FR-1.5). Bila tidak kosong, `playlist` menang atas `wallpaper`. |
| `playlist_interval_secs` | integer ≥ 1 | `60` | Lama setiap item playlist tampil. Wajib ≥ 1 bila `playlist` tidak kosong. |
| `playlist_order` | `"sequential"` \| `"shuffle"` | `"sequential"` | Urutan pemutaran playlist. |

### Spec wallpaper

Format: `<source>:<locator>`.

| Source | Contoh | Keterangan |
| --- | --- | --- |
| `image:` | `image:C:/Wallpapers/bg.png` | PNG, JPEG, WebP; AVIF butuh FFmpeg (rilis Windows sudah membundel). |
| `video:` | `video:C:/Wallpapers/clip.mp4` | MP4/MOV (H.264, HEVC) dan WebM (VP9). |
| `shader:` | `shader:plasma` atau `shader:C:/shaders/plasma.wgsl` | Shader WGSL single-pass; `plasma` adalah bawaan. |
| `package:` | `package:aurora.lwe` | Paket konten `.lwe` (zip berisi `manifest.toml` + asset). Lihat bagian Paket `.lwe`. |

Path relatif dicari di folder library; path absolut dipakai langsung. Spec
dengan source tak dikenal atau locator kosong ditolak saat validasi.

### Paket `.lwe`

Paket `.lwe` adalah file zip dengan `manifest.toml` di root:

```toml
format = 1
name = "Aurora"          # opsional
kind = "shader"          # "shader", "image", atau "video"
entry = "shader.wgsl"    # path relatif di dalam zip, pakai `/`
```

Semua file diekstrak ke `packages/<hash>` di cache dir saat wallpaper dimuat.
Path absolut, `..`, dan batas ukuran (manifest 64 KB, total 512 MB, 4096 file)
ditolak. Assign dengan `lwe set package:aurora.lwe --all`.

Contoh isi zip: `manifest.toml`, `shader.wgsl`, dan asset pendukung seperti
`textures/tex.png`. Input tekstur untuk shader (FR-2.4) belum tersedia, jadi
asset pendukung belum dipakai oleh renderer.

## `[default]`

Tabel dengan field yang sama seperti `[monitor."<ID>"]`. Dipakai untuk monitor
yang tidak punya entri `[monitor]` sendiri. Entri `[default]` tanpa `wallpaper`
dan tanpa `playlist` berarti monitor tanpa assignment (tidak ada yang dirender).

## Perubahan runtime vs config

- `lwe pause` / `lwe resume` hanya mengubah state di memori; tidak ditulis ke
  config.
- `lwe set` menulis assignment ke config dan menghapus `playlist` monitor itu
  supaya wallpaper baru langsung tampil.
- `lwe clear` menghapus assignment (`wallpaper`/`playlist`) dari config.
- `lwe library add|remove` mengubah `[general] library`.
- GUI Power & Media menulis `[general]` dan `[media]` lewat patch TOML, lalu
  mengirim `Reload` ke daemon.
