# LWEngine — panduan perintah terminal

> LWEngine punya dua program: `lwed` (daemon yang jalan di latar, jalankan sebagai wallpaper) dan `lwe` (klien CLI yang bicara dengan daemon lewat IPC lokal). Jalankan satu daemon per sesi login.

## Memulai daemon

```bash
# Jalankan lwed.exe (jadikan wallpaper, jalankan sebagai background)
target/release/lwed.exe
```

Lewat PowerShell:

```powershell
# Mulai daemon (taskbar tidak perlu; daemon punya jendela wallpaper sendiri)
target\release\lwed.exe
```

Daemon menulis log harian ke direktori datanya (`cargo run -p lwe-daemon -- doctor` untuk path lengkap). Hentikan dengan Task Manager atau kill proses.

## Klien CLI

Klien adalah `lwe`. Arahkan ke daemon yang sama (mesin dan sesi yang sama — pipinya lokal, jadi user biasa tanpa admin saja bisa):

```bash
lwe status
lwe status --json
lwe ping
```

Perintah umum:

### Status dan kesehatan

```bash
lwe status        # uptime, backend, monitor, apa yang sedang dirender
lwe status --json # JSON, cocok untuk script / dashboard
lwe ping          # apakah daemon sedang berjalan?
```

### Wallpaper

Atur wallpaper per monitor (`--monitor <ID>`) atau untuk semua monitor (`--all`):

```bash
# shader: plasma, hanya di monitor default
lwe set shader:plasma

# gambar diam, di semua monitor
lwe set image:C:/wallpapers/bg.png --all

# video, di semua monitor (kerja sama untuk gambar atau shader)
lwe set video:C:/wallpapers/clip.mp4 --all

# hentikan wallpaper di satu monitor
lwe clear --monitor ID-monitor-anda

# hentikan wallpaper di semua tempat
lwe clear --all

# daftar monitor beserta ID stabilnya (gunakan ID, bukan nama manusia)
lwe list
```

Resolusi mengikuti pengaturan `[media] max_height` di `config.toml`. Atur ke `0` untuk pakai tinggi monitor. Monitor lebih besar atau DPI lebih tinggi tidak mengubah ukuran konten yang dirender.

### Pause, resume, reload

```bash
lwe pause          # hentikan render tanpa hapus config
lwe resume         # kembali setelah pause
lwe reload         # baca ulang config dari disk (setelah ubah config.toml)
```

Pause juga menghentikan worker decode video; resume lanjut dari posisi playback yang tersisa.

### Playlist (FR-1.5)

Playlist diatur per monitor atau lewat `[default]` di `config.toml`:

```toml
[default]
playlist = ["video:aurora.mp4", "image:senja.png"]
playlist_interval_secs = 60      # default 60
playlist_order = "sequential"    # atau "shuffle"
```

Jika `playlist` tidak kosong, daemon mengganti item setelah interval. `lwe set`
menghapus playlist supaya wallpaper tunggal langsung berlaku. Kalau `pause` atau
aturan fullscreen/baterai aktif, playlist juga berhenti berputar.

### Crossfade (FR-1.6)

Durasi transisi diatur global di `[general]`:

```toml
[general]
crossfade_ms = 400   # default 400 ms, 0 = potong langsung (cut)
```

Crossfade berlaku saat wallpaper atau item playlist berganti:

- video → video di Windows (presenter D3D11 native) dan shader/konten GPU lain
  di renderer `wgpu`;
- gambar diam di Windows tetap digambar oleh desktop OS di luar transisi;
  saat crossfade aktif gambar dirender sebentar lewat GPU lalu diserahkan ke OS.
  Transisi gambar↔gambar dan gambar↔shader sudah ber-crossfade; gambar↔video
  native Windows masih potong langsung.

Di GUI, nilai ini ada di tab **Power & Media**.

### Log dan diagnostik

```bash
lwe logs           # tail log daemon untuk sesi ini
lwe doctor         # diagnostik instalasi: backend, config, path, jaringan, log dir
```

Atur level log dengan `RUST_LOG=lwe_render=debug,lwe_core=debug` hanya jika perlu output trace-level. File log harian; file lama tidak dipangkas otomatis.

## Jalankan video-benchmark

Benchmark mengukur daemon yang sedang berjalan, bukan renderer yang dipisah:

```bash
# 1) 45 detik video run di 30 fps
target/release/lwe-daemon.exe        # nama selain lwed.exe biar memori kecil
lwe set video:/tmp/lwe-qa/video1080p.mp4 --all
target/release/lwe-bench.exe --scenario video --duration 45s --fps 30 --file /tmp/lwe-qa/video1080p.mp4

# 2) Output: frame dirender, drop (NFR-3), CPU share (NFR-2), RSS (NFR-4)
```

Benchmark memilih **daemon live lewat PID**, bukan renderer simulasi, jadi angka cocok dengan apa yang dilihat user nyata.

## Jalankan idle-benchmark (NFR-1)

Wallpaper statis dipasang dulu, lalu ukur CPU daemon selama 60 detik:

```bash
lwe set image:assets\test\still.png --all
target/release/lwe-bench.exe --scenario idle --duration 60s
```

Hasilnya CPU sebagai persentase satu core (batas NFR-1 = 2%), dengan private
working set sebagai konteks. Skenario ini menolak monitor yang masih punya
surface GPU, jadi hentikan video atau shader dulu (`lwe set image:... --all`).

Catatan khusus video:

- Daemon harus jalan dulu; bench tidak memulai daemon.
- `lwe set` menulis path video ke user config; kalau ingin kembali ke wallpaper sebelumnya, simpan salinan `config.toml` dulu.
- Proses bernama `lwed.exe` membesar working set di mesin ini; kasih nama build lain saat ukur memori.
- Jika video gagal decode, daemon laporkan error OS dan awetkan konten sebelumnya — tidak fallback ke placeholder berputar.
- Jalur HW decode (D3D12VA shared texture) butuh library dev ffmpeg saat build. Cek dengan `cargo check -p lwe-daemon --features video-ffmpeg`; rilis Windows sudah membundel DLL FFmpeg (decoder in-process untuk video dan AVIF).

## Troubleshooting cepat

- "lwe: failed to reach lwed" — daemon belum berjalan atau berhenti. Mulai ulang.
- Video nggak muncul — cek log dengan `lwe logs`. Rilis Windows memakai decoder in-process (tidak butuh `ffmpeg.exe`); build source default butuh `ffmpeg`/`ffprobe` di PATH atau set `LWE_FFMPEG`.
- Memori naik terus saat pause — bug lama, sudah diperbaiki: pause sekarang menghentikan upload frame (lihat `CHANGELOG.md`).
- SSD nyala — biasanya dari pipe traffic video (membaca frame decode), bukan write SSD.
