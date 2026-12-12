# Benchmarks

Hasil benchmark LWEngine. Angka di sini adalah **hasil terukur**, bukan target.
Target ada di [`PRD.md`](./PRD.md) §6.

## Cara menjalankan

```bash
cargo run --release -p lwe-bench -- --frames 600 --size 1920x1080
```

M0 hanya punya satu skenario: **offscreen gradient**. Skenario ini mengukur
biaya CPU untuk encode + submit satu frame ke `wgpu` (bukan waktu eksekusi GPU),
karena itu yang menentukan apakah render thread bisa menjaga pacing. Skenario
video dan wallpaper statis menyusul di M2.

## Environment

Catat selalu: CPU, GPU, driver, OS build, resolusi, dan compositor (Linux).

| Field | Nilai |
| --- | --- |
| Tanggal | 2026-12-12 |
| Build | `0.1.0` (commit M0) |
| CPU | (isi) |
| GPU | AMD Radeon(TM) Graphics (IntegratedGpu) |
| Driver | (isi) |
| OS | Windows (versi build: isi) |
| Backend wgpu | Vulkan |
| Resolusi | 1920x1080 |

## M0 — offscreen gradient

Perintah: `cargo run --release -p lwe-bench -- --frames 300`

| Metrik | Nilai |
| --- | --- |
| Submit rate | 1390 fps (0.22 s untuk 300 frame) |
| CPU/frame p50 | 0.504 ms |
| CPU/frame p95 | 2.139 ms |
| CPU/frame p99 | 6.352 ms |
| CPU/frame max | 9.229 ms |

Angka ini mengukur biaya CPU encode + submit, bukan waktu GPU. p99/max yang
lebih tinggi berasal dari alokasi dan sinkronisasi sesekali; cukup untuk
mensubmit 60 fps (16.6 ms budget) dengan margin besar, tapi belum menjadi
baseline rilis karena mesin ini adalah laptop/APU, bukan mesin referensi.

> Debug build tidak boleh dipakai untuk klaim performa. Jalankan dengan
> `--release` dan isi tabel environment di atas.

## M2 — video 1080p30, jalur NV12 vs RGBA

Klip uji: H.264 `testsrc2` 1920x1080@30, 20 detik, dibuat dengan
`ffmpeg -f lavfi -i testsrc2=size=1920x1080:rate=30:duration=20`.
Decode **software** (`hwaccel=software`, sumber 1080p tidak memenuhi rasio 1.5x
untuk HW decode). Output 1920x1080 di monitor 1920x1200.

Metode: `lwed --config <berkas sementara>` dijalankan 8–10 detik untuk warmup,
lalu CPU diukur dari `TotalProcessorTime` proses `lwed` + `ffmpeg` selama
15–20 detik. Angka adalah persen dari satu core.

| Varian | ffmpeg | lwed | Total |
| --- | --- | --- | --- |
| HEAD sebelum NV12 (pipe RGBA) | 79.0% | 85.5% | 164.5% |
| NV12, tanpa pacing | 157.3% | 70.8% | 228.1% |
| **NV12 + pacing fps sumber** | 26.3–30.6% | 8.4–8.6% | 34.7–39.2% |

Catatan penting:

- Versi NV12 tanpa pacing lebih boros daripada RGBA: buffer dipakai ulang, jadi
  pipe cepat kosong dan `ffmpeg` decode secepat CPU, bukan secepat playback.
  Pacing di worker video (`pace()` di `lwe-daemon`) menutup celah itu.
- RSS `lwed` tetap sekitar 195–200 MB pada jalur ini, di atas target M2
  (≤150 MB). Belum diselidiki.
- Satu mesin (APU terintegrasi), satu sampel untuk baris HEAD. Target M2
  (CPU ≤ 8% satu core) belum tercapai; sisa biaya ada di decode software.

## Baseline per platform (diisi saat M1/M2)

| Skenario | Windows | Linux X11 | Linux Wayland |
| --- | --- | --- | --- |
| Statis 1080p idle | — | — | — |
| Video 1080p60 HW decode | — | — | — |
| Video 1080p60 software decode | — | — | — |
| Shader 1080p60 | — | — | — |
| RSS daemon | — | — | — |
| Start → frame pertama | — | — | — |

## Aturan pengukuran

- Jangan menjalankan benchmark saat ada proses berat lain.
- Laporkan median dari minimal 3 run.
- Sertakan commit hash dan versi driver.
- Jangan mengklaim performa dari build debug.
