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

## M2 — jalur in-process (`video-ffmpeg`)

Diukur pada mesin yang sama (APU terintegrasi, Windows 11), build **debug**,
satu sampel 5 detik per jalur, wallpaper `video:C:/Users/Yuu/Downloads/Video/wp-1080p.mp4`
(1920x1080, 30 fps, D3D11VA). Daemon dijalankan dengan `--features video-ffmpeg`
untuk jalur in-process dan tanpa feature untuk jalur subprocess (default).

| Jalur | Decode | CPU `lwed` (satu core) | RSS `lwed` |
| --- | --- | --- | --- |
| Subproses (default) | D3D11VA via `ffmpeg` | ~60% | ~230 MB |
| In-process (`video-ffmpeg`) | D3D11VA in-process | ~69% | ~313 MB |

Catatan:

- In-process tidak lebih cepat pada mesin ini: transfer frame dari D3D11 ke
  memori sistem (`av_hwframe_transfer_data`) plus scaling NV12 di dalam proses
  menambah biaya dibanding pipe NV12 yang sudah ada. RSS juga lebih tinggi karena
  `ffmpeg-next`/bindgen metadata dan buffer dekoder in-process.
- Angka ini adalah build debug dan satu sampel per jalur, jadi **bukan**
  baseline rilis. Jalankan `--release` dengan minimal 3 run sebelum memakai
  angka ini untuk klaim performa.
- Jalur in-process tetap berguna untuk platform yang tidak ingin memanggil
  proses eksternal, dan untuk HW decode di Linux (M4/M5) di mana `ffmpeg` CLI
  mungkin tidak terpasang.

## M2 — zero-copy D3D12 (FFmpeg decode di device wgpu)

Diukur pada mesin yang sama, **build `--release`** (`cargo build --release -p
lwe-daemon --features video-ffmpeg`), wallpaper `video:` dari file H.264 lokal,
D3D12VA, satu monitor 1920x1200, output 1920x1080.

FFmpeg membuka `AVD3D12VADeviceContext` dengan device DX12 milik wgpu
(`external_device`), jadi frame hasil decode sudah berada di device yang sama.
Renderer membungkus `ID3D12Resource` dari frame itu dengan `texture_from_raw`:
tidak ada `OpenSharedHandle`, tidak ada transfer ke memori CPU.

| Sumber | Resolusi / fps | CPU `lwed` (satu core) | Frame drops |
| --- | --- | --- | --- |
| H.264, D3D12VA, external device | 1920x1080 @ 30 | **3,9%** | 2 (saat start) |
| H.264, D3D12VA, external device | 1920x1080 @ 60 | **5,5–7,3%** | 2 (saat start) |

Metode: `TotalProcessorTime` proses `lwed` dibaca dua kali (10 detik dan 20 detik
jeda), selisihnya dibagi durasi dan dinyatakan sebagai persen **satu core**.
Tidak ada proses `ffmpeg`; semua decode berjalan di dalam `lwed`.

Catatan:

- Target NFR-2 (≤ 8% satu core untuk 1080p60 dengan HW decode) tercapai pada
  jalur ini, dengan rentang 5,5–7,3%. Nilai 3,9% untuk 1080p30 diukur pada
  sampel terpisah dengan build yang sama.
- Hanya berlaku saat `external_device` aktif: Windows + feature `video-ffmpeg` +
  HW decode D3D12VA. Jalur lain (subprocess, upload NV12, shared handle)
  memakai angka di tabel sebelumnya.
- RSS video 1080p60 stabil di ~413 MB selama 60 detik (tidak naik), jadi tidak
  ada kebocoran per frame. Angka 413 MB berasal dari build sebelum perbaikan
  `MemoryHints` dan jalur attach di bagian berikut; angka terbaru ada di sana.

## M2 — Memori `lwed` per jenis konten

Metode: `lwed` dijalankan 3 detik, lalu `WorkingSet64` proses dan counter
`\GPU Process Memory(*)\Local Usage` untuk PID itu dibaca sebelum dan sesudah
jeda 15–20 detik (`scripts/measure.ps1` di repo ini). Build `--release`,
fitur `video-ffmpeg`, satu monitor 1920x1200, output 1920x1080, driver AMD
Radeon (iGPU, UMA), Windows 11 24H2.

| Konten | RSS stabil | Memori GPU proses | CPU |
| --- | --- | --- | --- |
| Gambar statis (wallpaper OS, tanpa device GPU) | **56 MB** | **0 MB** | 0,4% satu core |
| Video 1080p60, D3D12VA zero-copy (build lama) | **413 MB** | 497 MB | 3,7–7,4% satu core |

Rincian dari pengukuran bertahap pada jalur video:

| Tahap | RSS |
| --- | --- |
| Proses hidup, belum ada GPU | 51 MB |
| Device GPU dibuat (`ensure_device`) | 312 MB |
| Surface dikonfigurasi | 315 MB |
| Video berjalan (decode + import) | 413 MB |

Jadi ~261 MB muncul tepat saat device dibuat, sebelum satu tekstur milik kita
ada. Angka pembanding: aplikasi wgpu polos dengan jendela 1920x1200 (contoh
`gradient`) juga memakai 244 MB, dan hasilnya sama dengan backend Vulkan
(244 MB). Ini biaya driver untuk APU UMA: memori GPU dipetakan ke working set
proses.

## M2 — Perbaikan NFR-4: `MemoryHints` dan jalur attach

Dua penyebab ditemukan saat mengukur ulang:

1. Jalur attach lama memakai `enumerate_adapters`, dan backend DX12 membuat
   `ID3D12Device` permanen untuk setiap adapter (wgpu issue #9932). Sekarang
   attach memakai `request_adapter` dengan `compatible_surface` saja, jadi
   hanya satu device yang dibuat.
2. Kebijakan alokasi default wgpu (`Performance`) memesan blok memori device
   ~128 MB; ini terlihat sebagai lompatan ~120 MB pada frame pertama di 1080p.
   `MemoryHints::MemoryUsage` memakai blok kecil (8/4 MB) dan menghapusnya.

Pengukuran build `--release` dengan contoh `rss_probe_renderer`, jendela
1920x1080 milik proses sendiri (Windows 11 24H2, Radeon iGPU):

| Konten | RSS stabil |
| --- | --- |
| Shader 1080p (`plasma`) | **129 MB** |
| Gambar 1080p (Cover) | **117 MB** |
| Video NV12 1080p (satu frame) | **117 MB** |

| Tahap (jalur video) | RSS |
| --- | --- |
| Jendela dibuat | 15 MB |
| `Renderer::new` (tanpa device) | 19 MB |
| Attach: adapter + device + konfigurasi surface | 90 MB |
| Frame video pertama dipresentasikan | 112 MB |
| Stabil setelah 6 detik | 117 MB |

Catatan penting: jendela di atas adalah jendela biasa, bukan wallpaper yang
menempel ke desktop shell. Angka end-to-end setelah `explorer.exe` dijalankan ada
di bagian berikutnya, dan hasilnya jauh lebih tinggi.

Selama pengukuran ini juga ditemukan bug: `Renderer::attach` tidak memanggil
`surface.configure`, sehingga present pertama panic ("Surface is not configured
for presentation"). Sudah diperbaiki; contoh `rss_probe_renderer` sekarang
mempresentasikan 350+ frame tanpa error.

Konsekuensinya:

- Wallpaper statis diserahkan ke wallpaper desktop OS
  (`DisplayBackend::set_desktop_wallpaper`, ADR-0007), jadi tidak ada device,
  tidak ada VRAM, dan RSS 56 MB — **NFR-4 (≤ 150 MB) tercapai untuk wallpaper
  statis**. Jalur GDI dibuang: di Windows 11 24H2 wallpaper desktop dilukis
  lapisan komposisi di atas jendela GDI, sehingga lukisan `WM_PAINT` tetap
  tidak terlihat (diuji dengan warna uji).
- Video dan shader tetap butuh device GPU untuk decode dan present. Dengan
  `MemoryHints::MemoryUsage`, device + surface + frame pertama berhenti di
  ±117 MB pada jendela biasa 1080p, jadi jalur render sudah di bawah NFR-4.
  Sisa yang belum diukur adalah buffer decode video di daemon. Device dilepas
  lagi (`Renderer::release_gpu_if_idle`) begitu semua monitor kembali ke konten
  statis.
- Pool surface decoder D3D12VA menyumbang ~70–80 MB dari memori GPU video.
  `extra_hw_frames` tidak mengubah ukuran pool di FFmpeg 7.x, jadi biaya itu
  belum bisa dipangkas dari sisi pemanggil.

## M2 — Pengukuran end-to-end `lwed` (desktop shell aktif)

`explorer.exe` dijalankan, `lwed` release (default features, decode lewat proses
`ffmpeg`) attach ke `WorkerW`. Video uji: klip sintetis 20 detik 1920x1080 h264
30 fps. Angka = working set proses `lwed`.

Mesin: Windows 11 24H2 build 26100.2605, Ryzen 5 7535HS / Radeon iGPU (UMA),
satu monitor 1920x1200. `lwe status`: `attached = 1`, `frame_drops = 0` selama
lebih dari 9 menit pemutaran.

| Konten | RSS stabil |
| --- | --- |
| Tidak ada wallpaper (tidak ada device) | 21,5 MB |
| Gambar statis (wallpaper OS, device dilepas) | 60,8 MB |
| Shader 1080p (`plasma`) | 315,7 MB¹ |
| Video 1080p30 h264 | **120,2 MB** |
| Video 1080p30 h264¹ | 327,3–328,8 MB |

¹ Diukur saat binary bernama `lwed.exe` di mesin ini; lihat "Faktor nama proses"
di bawah. Angka 120,2 MB adalah angka yang mewakili produk: binary yang sama,
nama file lain, wallpaper video yang sama, RSS tetap 120,2 MB selama 20 sampel
(±60 detik) dan CPU ±3,5% satu core.

Jadi **NFR-4 (≤ 150 MB) tercapai untuk video 1080p** (120,2 MB) selama faktor
nama proses di bawah tidak aktif.

## Faktor nama proses (temuan, bukan bug di kode kita)

Di mesin uji ini, sebuah aturan di luar proyek menambah ±190 MB saat swapchain
dibuat, dan aturan itu mencocokkan **nama file proses** persis `lwed.exe`
(case-sensitive). Bukti:

| Binary | Nama file | RSS di `surface.configure` |
| --- | --- | --- |
| `probe_min` (renderer + backend saja) | `lwed.exe` | 284,9 MB |
| `probe_min` (sama persis) | `k3j9.exe` | 100,5 MB |
| `lwed` penuh | `foo_probe.exe` | 103,3 MB |
| `lwed` penuh | `lwed.exe` | 272,1 MB |

Yang sudah disingkirkan sebagai penyebab:

- **Kode kita**: binary yang sama, byte identik, hanya nama file yang berbeda —
  hasilnya 100 MB vs 285 MB. Eksperimen `lwed --probe-attach` dengan runtime
  tokio dan logging dimatikan tetap 273 MB.
- **DLL/hook**: daftar modul kedua proses identik (58 modul, selisih hanya nama
  exe). Tidak ada DLL yang di-inject.
- **Memori GPU**: `\GPU Process Memory(*)\Local Usage` sama di kedua kasus,
  103,1 MB. Jadi selisihnya memori CPU (private commit), bukan VRAM.
- **API, ukuran, dan z-order**: DX12 dan Vulkan sama; surface 960x600 dan jendela
  640x480 tetap mahal; `WS_EX_NOREDIRECTIONBITMAP`, parent `Progman` vs
  `WorkerW`, dan posisi `HWND_TOP` tidak mengubah apa pun.
- **Nama mirip**: `LWED.EXE`, `Lwed.exe`, `lwed2.exe`, `lwed_x.exe`, `alwed.exe`,
  `lwe.exe` semuanya murah. Hanya `lwed.exe` yang mahal.
- **Konfigurasi AMD/Radeon Software**: tidak ada entri `lwed` di
  `gmdb.blb`/`RGStats.db`/registry AMD.

Dugaan yang belum terbukti: sebuah agen tangkap-layar/manajemen pihak ketiga yang
berjalan sebagai SYSTEM di mesin ini (`SU*`, `UltraViewer_Service`) menyimpan
nama `lwed.exe` di daftar pantau dan meminta salinan swapchain kita. Untuk
memastikan, hentikan layanan tersebut (butuh admin) lalu ukur ulang.

**Aturan ukur:** jalankan binary dengan nama berkas selain `lwed.exe`
(mis. `lwed-bench.exe`) bila angka RSS terlihat dua kali lipat dari perkiraan.

## Tahap di dalam `lwed` (`lwed --probe-attach`)

`lwed --probe-attach[=main|thread|window|small|logged]` menjalankan satu siklus
attach yang sama dengan daemon, lalu mencetak working set tiap langkah dan
berhenti tanpa membuka IPC. Probe berjalan sebelum runtime tokio dan logging,
kecuali `logged`.

| Tahap | `lwed.exe` (terkontaminasi) | nama lain |
| --- | --- | --- |
| Mulai | 8,5 MB | 8,2 MB |
| Jendela wallpaper | 10,5 MB | 10,2 MB |
| `Renderer::new` | 15,5 MB | 15,2 MB |
| **`surface.configure` (swapchain)** | **272,1 MB** | **83,5–100,2 MB** |
| Shader diunggah | 274,5 MB | 85,7 MB |
| Setelah 6 detik frame | 296,3 MB | 108–125 MB |
| Setelah device dilepas | 57,9 MB | — |

Pemangkasan buffer worker (antrean 2→1, pool 4→2) tidak menurunkan RSS terukur:
327,4 MB (nilai lama) vs 327,3 MB (nilai baru) di video yang sama, diukur pada
nama berkas yang terkontaminasi. Render thread sanggup mengonsumsi 30 fps, jadi
backlog tidak pernah penuh.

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
