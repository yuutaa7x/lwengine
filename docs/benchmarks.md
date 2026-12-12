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
| CPU | AMD Ryzen 5 7535HS with Radeon Graphics |
| GPU | AMD Radeon(TM) Graphics (IntegratedGpu) |
| Driver | 24.10.29.01-240714a-405988C-AMD-Software-Adrenalin-Edition |
| OS | Windows 11 24H2 (build 26100.2605) |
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

## M2 — video 1080p, jalur NV12 dan HW decode

Klip uji: H.264 `testsrc2` 1920x1080, 20 detik, dua varian: 30 fps dan 60 fps,
dibuat dengan `ffmpeg -f lavfi -i testsrc2=size=1920x1080:rate=<fps>:duration=20
-c:v libx264 -preset veryfast`. Output 1920x1080 di monitor 1920x1200.

Metode: `lwed --config <berkas sementara>` dijalankan 9 detik untuk warmup, lalu
CPU diukur dari `TotalProcessorTime` proses `lwed` + `ffmpeg` selama 15 detik,
tiga run berurutan. Angka adalah persen dari satu core.

**Jalur NV12 vs RGBA (1080p30), sebelum HW decode dipakai di skala 1:1:**

| Varian | ffmpeg | lwed | Total |
| --- | --- | --- | --- |
| HEAD sebelum NV12 (pipe RGBA) | 79.0% | 85.5% | 164.5% |
| NV12, tanpa pacing | 157.3% | 70.8% | 228.1% |
| NV12 + pacing fps sumber, software decode | 26.3–30.6% | 8.4–8.6% | 34.7–39.2% |

**Setelah aturan rasio 1.5x dihapus (`hw_decode = "auto"` selalu memakai HW
bila probe berhasil):**

| Sumber | Decode | ffmpeg | lwed | Total |
| --- | --- | --- | --- | --- |
| 1080p30 | software (`hw_decode = "off"`) | 12.3–13.3% | 8.0–9.2% | 20.3–22.5% |
| 1080p30 | D3D11VA | 3.6–5.0% | 7.9–8.8% | 11.6–13.3% |
| 1080p60 | software | 20.7–22.2% | 17.8–21.0% | 39.7–41.8% |
| 1080p60 | D3D11VA | 5.3–6.9% | 14.3–14.5% | 20.7–21.4% |

Catatan penting:

- Release build, satu mesin (APU terintegrasi). Angka kanan adalah rentang tiga
  run, bukan median. Sampel HEAD sebelum NV12 hanya satu run.
- Aturan lama `source_height / output_height >= 1.5` berasal dari era pipe RGBA:
  frame di-download utuh 4 byte per piksel, jadi HW decode kalah saat 1:1.
  Dengan pipe NV12 (1.5 byte per piksel) HW decode menang juga di 1:1, di 30 dan
  60 fps. Aturan itu dihapus; probe `ffmpeg -hwaccel <x> -frames:v 1` tetap
  menjaga file yang tidak didukung driver di jalur software.
- Versi NV12 tanpa pacing lebih boros daripada RGBA: buffer dipakai ulang, jadi
  pipe cepat kosong dan `ffmpeg` decode secepat CPU, bukan secepat playback.
  Pacing di worker video (`pace()` di `lwe-daemon`) menutup celah itu.
- Sisa biaya kini ada di `lwed` sendiri: ~14% satu core pada 1080p60, padahal
  decode (ffmpeg) hanya ~6%. Present mode diubah dari AutoVsync ke Mailbox (pilih
  dari capabilities, fallback Fifo) karena AutoVsync busy-wait pada driver ini;
  itu menurunkan lwed dari ~18% ke ~14%. Target M2 (total ≤ 8%) belum tercapai;
  yang perlu diperiksa berikutnya adalah biaya upload per frame (3 MB per frame).
- RSS `lwed` ~187 MB dengan wallpaper gambar statis dan ~197 MB dengan video
  (stabil, tidak naik selama 25 detik). Jadi ~187 MB adalah baseline wgpu/driver
  sebelum konten apa pun, di atas target M2 (≤150 MB). Lihat catatan di bawah.
- Satu mesin (APU terintegrasi), satu sampel untuk baris HEAD. Target M2
  (CPU ≤ 8% satu core) belum tercapai; sisa biaya ada di decode software.

## M2 — RSS baseline `lwed`

Metode: `lwed` dijalankan 12 detik, lalu `WorkingSet64` dibaca tiap detik selama
12–25 detik (PowerShell). Satu monitor, satu wallpaper.

| Konten | RSS stabil | Catatan |
| --- | --- | --- |
| Gambar statis 1920x1080 | 186.9 MB | tidak bergerak selama 25 detik |
| Video 1080p30 | 196.6–196.8 MB | tidak naik selama 20 detik |

Artinya sekitar 187 MB sudah dipakai sebelum konten apa pun dirender. Investigasi lazy GPU init (device dibuat hanya saat `attach`, dari surface yang
ada) menghapus rebind dan device probe yang dibuang, tetapi RSS tetap ~185 MB.
Uji backend Vulkan menunjukkan adapter Vulkan ada tetapi tidak bisa present
(downlevel) dan rebind ke DX12 tetap terjadi, jadi RSS tetap ~185 MB. Angka ini
adalah baseline satu device DX12 pada driver AMD ini, bukan kebocoran. Target
NFR-4 (≤150 MB) tidak tercapai pada perangkat ini; butuh backend lain yang
benar-benar present-capable (mis. Vulkan yang lebih baru) atau revisi target.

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
