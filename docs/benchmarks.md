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
