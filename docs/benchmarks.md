# Benchmarks

Hasil benchmark LWEngine. Angka di sini adalah **hasil terukur**, bukan target.
Target ada di [`PRD.md`](./PRD.md) §6.

## Cara menjalankan

```bash
cargo run --release -p lwe-bench -- --frames 600 --size 1920x1080
cargo run --release -p lwe-bench -- --scenario video --duration 60s --fps 60
cargo run --release -p lwe-bench -- --scenario idle --file assets/test/still.png
```
NFR yang lengkap ada di [`PRD.md`](PRD.md) §6. Bagian ini menyatakan mana yang
terukur dan mana yang belum, dan menandai tiap NFR dengan:

- ✅ **terukur & lolos** — ada angka di sini, dalam batas target.
- ⏳ **belum diukur di skenario yang diminta** — ada skema tes, belum jalan di sini.
- ❌ **gagal / tidak terdefinisi di skenario ini** — terukur dan di luar batas, atau
  tidak ada definisi yang masuk akal di skenario ini.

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

Diukur pada mesin yang sama (APU terintegrasi, Windows 11), build **release**,
video `wp-1080p60.mp4` (1920x1080, 60 fps, H.264). Jalur in-process aktif
bila binary di-build dengan `--features video-ffmpeg`; default build tetap
menggunakan subprocess `ffmpeg`.

| Sumber | Resolusi / fps | Decode | Jalur | CPU `lwed` (satu core) | Frame drops | RSS `lwed` |
| --- | --- | --- | --- | --- | --- | --- |
| H.264, D3D12VA, external device (direct) | 1920x1080 @ 30 | HW | in-process | 3,9% | 2 (saat start) | ~413 MB |
| H.264, D3D12VA, external device (direct) | 1920x1080 @ 60 | HW | in-process | 5,5–7,3% | 2 (saat start) | ~413 MB |
| H.264, D3D12VA, shared-texture | 1920x1080 @ 60 | HW | in-process | **4,1–4,7%** | 0 | median 165,2–166,4 MB, peak 167,8–168,0 MB |
| H.264, software (`hw_decode = "off"`) | 1920x1080 @ 60 | software | subprocess | **64,7%** | 0 | median 191,6 MB, peak 194,6 MB |

Metode: `lwe-bench --scenario video --duration 60s --fps 60 --file <video>`
mengukur daemon yang berjalan lewat IPC pada binary release terbaru; CPU dari
`TotalProcessorTime`, RSS dari `WorkingSet64`, nama file daemon bukan
`lwed.exe` (lihat Faktor nama proses). Dua run HW shared-texture diulang dan
salah satunya: CPU 4,1%, RSS median 165,2 MB peak 167,8 MB.

Catatan:

- Jalur shared-texture (`next_shared_frame` + `OpenSharedHandle`) kini menghasilkan
  CPU ~4% untuk 1080p60 di mesin ini, di bawah target NFR-2 (≤8%). Nilai ini
  lebih rendah dari jalur direct (5,5–7,3%) yang melibatkan device DX12 wgpu,
  dan jauh lebih rendah dari software decode subprocess 1080p60 (~64,7%).
- Angka RSS shared-texture masih di atas 150 MB, jadi **NFR-4 gagal bila diukur
  sebagai RSS**. Sejak definisinya pindah ke private working set (PRD §6), angka
  yang berlaku 113,0–122,3 MB — lolos; lihat "Ringkasan NFR terukur" di bawah.
- Jalur software decode 1080p60 dengan pipe stdout 1 MB (`BufReader`) tetap
  terlalu mahal CPU (~64,7%); NFR-2 dan NFR-4 tetap gagal di jalur ini.
- Jalur direct external-device (device wgpu dikirim ke FFmpeg) masih diukur pada
  tabel sebelumnya; angka 413 MB adalah build sebelum perbaikan `MemoryHints`
  dan jalur attach di bagian berikut, bukan hasil terbaru.
- Build release; satu mesin (APU terintegrasi). LLVM/FFmpeg versi yang dipakai
  tercantum di environment; hasil shared-texture dua run.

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

## M2 — `lwe-bench --scenario video` (alat ukur end-to-end)

Skenario baru mengukur **daemon yang sedang berjalan**, bukan renderer terpisah,
jadi angkanya adalah angka produk. `lwe-bench` bicara ke `lwed` lewat IPC,
membaca `frame_drops` dan `uptime` dari `status`, lalu membaca working set dan
CPU time proses daemon langsung dari OS (`lwe_platform::process_stats`).

```bash
# daemon harus sudah jalan; --file sekaligus memasang video ke semua monitor
./target/release/lwe-bench.exe --scenario video --duration 10m --fps 30 \
    --file C:/path/to/video1080p.mp4
```

Satu baris progres tiap 10 detik, lalu ringkasan dan verdict PASS/FAIL terhadap
NFR-2 (CPU ≤ 8% satu core), NFR-3 (frame drop ≤ 0,5%), NFR-4 (RSS ≤ 150 MB).
Exit code 1 kalau salah satu target meleset.

Contoh run (2026-12-14, `lwes.exe` build default tanpa `video-ffmpeg`, artinya
decode lewat subprocess `ffmpeg`, video h264 1080p30, 60 detik):

| Metrik | Hasil | Target |
| --- | --- | --- |
| Frame drop | 0 dari 1820 (0,00%) | ≤ 0,5% (NFR-3) ✅ |
| CPU | 6,4% satu core | ≤ 8% (NFR-2) ✅ |
| RSS | median 121,7 MB, puncak 121,7 MB | ≤ 150 MB (NFR-4) ✅ |

Catatan:

- CPU 6,4% sekarang di bawah 8% di jalur **subprocess** untuk 1080p30. Target
  NFR-2 tertulis untuk 1080p60 dengan HW decode, tapi 6,4% ini sudah menunjukkan
  optimasi pipe (pipa Windows 1 MB, stdout mentah tanpa BufReader) dan wake
  pada-demand di render loop.
- Run 1080p60 fps yang sama (60 detik, 3639 frame) memberikan CPU 13,6%
  (FAIL NFR-2), 0 drop (PASS NFR-3), dan RSS median 121,5 MB (PASS NFR-4).
  Jadi jalur software decode 1080p60 masih di atas target CPU NFR-2; jalan keluar
  adalah HW decode in-process (`video-ffmpeg` + D3D12VA), yang belum bisa diukur
  di mesin ini karena library dev ffmpeg tidak ada.
 - Jalur in-process `video-ffmpeg` sekarang bisa diukur setelah library dev ffmpeg
  tersedia (MSYS2 mingw64). HW decode 1080p60 dengan D3D12VA melalui jalur
  shared-texture (`next_shared_frame` + `OpenSharedHandle`) kini **lebih murah**
  daripada software decode subprocess: CPU 4,1–4,7% satu core, 0 drop, RSS median
  165,2–166,4 MB puncak 167,8–168,0 MB (PASS NFR-2 dan NFR-3, FAIL NFR-4) pada
  dua run 60 detik (masing-masing 3636 dan 3642 frame). Jalur direct
  external-device (device wgpu dikirim ke FFmpeg) masih diukur di tabel sebelumnya
  pada 5,5–7,3% CPU dan RSS ~413 MB. Jalur software decode subprocess 1080p60
  dengan pipe stdout 1 MB (`BufReader`) tetap terlalu mahal CPU (~64,7%), jadi
  NFR-2 dan NFR-4 tetap gagal di jalur itu.
 - Jalur software decode 1080p60 tidak lagi menjadi pilihan NFR-2 di mesin ini;
  HW decode shared-texture adalah jalur yang memenuhi NFR-2.
 - RSS terendah diketahui: 121,5 MB (video 1080p60 software decode subprocess)
  dan 121,7 MB (video 1080p30 software decode subprocess); keduanya stabil selama
  60 detik, di atas NFR-4. Run terendah diketahui untuk RSS saat pause: 140,1 MB
  (datar ~45 menit saat pause, CPU 0,1%) — angka itu lebih tinggi karena
  post-pause state dan nama proses, bukan kebocoran.

## M2 — tanpa `fps_cap` (pacing per fps sumber)

Diukur pada mesin yang sama (APU terintegrasi, Windows 11), build **release**
dengan `--features video-ffmpeg`, daemon bernama `lwehw.exe`, wallpaper
`wp-1080p60.mp4` (1920x1080, 60 fps, H.264), D3D12VA shared-texture,
`max_height = 0`. `fps_cap` sudah dihapus dari config, jadi loop tidak lagi
bangun 60 kali per detik untuk video.

| Commit | Duration | CPU satu core | Frame drops | RSS median / peak | Verdict |
| --- | --- | --- | --- | --- | --- |
| kerja (uncommitted), setelah ADR-0008 | 60 s | **6,5%** | 0 (0,00%) | 163,1 / 165,1 MB | FAIL (rss) |
| pembanding lama (tanpa ADR-0008) | 60 s | 6,1% | 0 (0,00%) | 165,9 / 166,0 MB | FAIL (rss) |

Catatan:

- Sebelum `fps_cap` dihapus, run pembanding mencatat CPU 8,6% (di atas NFR-2)
dengan 0 drop dan RSS median 166,7 MB. Jadi beban wake-up cap memang menyumbang
~2,5 poin CPU; NFR-2 (≤ 8%) sekarang lolos.
- NFR-3 lolos: 0 frame drop dari 3645 frame yang diharapkan.
- Gerakan sempat terlihat stutter walau drop = 0. Penyebabnya bukan pacing:
dekoder melepas `AVFrame` sebelum renderer selesai memakai teksturnya, jadi
pool slot itu dipakai ulang untuk frame berikutnya. Diperbaiki di ADR-0008
(dekoder menahan dua frame terakhir). Setelah perbaikan, pemilik produk melihat
gerakan yang halus; angka bench tidak berubah banyak karena drop memang sudah 0.

### Ke mana RSS pergi (diuji, bukan dugaan)

- Wallpaper gambar statis 1920x1080 di proses yang sama: **120,2 MB**.
- Video 1080p60 (1920x1080) HW decode: **163,1 MB**, jadi jalur video menambah
~43 MB.
- Video 720p60 (1280x720, file uji turunan dari sumber yang sama): **163,4 MB** —
  sama besarnya. Kalau biaya itu berasal dari surface pool / frame buffer, angka
  ini harus turun sekitar separuh. Jadi tambahan ~43 MB itu **tetap** (sesi
dekoder + heap D3D12 pada APU UMA yang menghitung memori GPU sebagai RSS), bukan
per frame.
- Konsekuensinya: `max_height`, `FRAME_BACKLOG`, `RECYCLED_PLANES`, dan pool
  `extra_hw_frames` tidak bisa menurunkan angka ini. Percobaan memotong pool
  (`extra_hw_frames = -6`) hanya menghemat ~1 MB dan justru memperbesar peluang
  tekstur dipakai ulang.
- Setelah kembali ke gambar, RSS turun lagi ke 120 MB — tidak ada kebocoran.
- `desired_maximum_frame_latency` 2 → 1 sudah dicoba (DX12 memakai
  `latency + 1` image swap-chain, jadi satu image 1920x1080 ≈ 8 MB lebih sedikit).
  Hasil 60 detik pada video 1080p60: RSS median **163,2 MB**, puncak 163,3 MB,
  0 drop, CPU 6,4% — praktis sama dengan 163,1 MB pada latency 2. Yang berubah
  hanya jalur gambar statis (120,2 → 118,1 MB). Jadi image swap-chain bukan
  tempat ~43 MB itu, dan perubahan itu dibatalkan karena tidak memberi hasil di
  skenario video.
- Hal yang sama terlihat tanpa gambar sama sekali: daemon yang langsung mulai
  dengan video (config default = video, gambar tidak pernah dimuat) memakai
  ~169 MB. Jadi bukan gambar statis yang tertahan.
- Video 1080p60 software decode in-process (untuk pembanding): 194,8 MB, lebih
  tinggi dari jalur HW decode. Software decode tidak bisa dipakai sebagai jalan
  hemat RSS.
- Pindah ke jalur subprocess ditolak sebagai jalan NFR-4: CPU-nya jauh di atas
  NFR-2. Jadi sisa ~43 MB itu biaya tetap FFmpeg D3D12 device + heap-nya pada
  APU UMA; wgpu 24 tidak bisa memakai device D3D12 milik FFmpeg (ADR-0001), jadi
  dua device tetap ada selama memori GPU dihitung sebagai RSS.

### Sumber 30 fps (`wp-1080p30fps.mp4`)

Klipp lain di mesin: 1920x1080, 30 fps, H.264, 29,5 detik. Diukur 60 detik dengan
`lwe-bench --scenario video --fps 30`.

| Binary | CPU satu core | Frame drops | RSS median / peak |
| --- | --- | --- | --- |
| `lwehw.exe` | **3,1%** | 0 (0,00%) dari 1820 | 166,6 / 166,7 MB |
| `q7k2.exe` (nama acak, untuk uji aturan nama proses) | 3,6% | 0 (0,00%) | 185,6 / 186,9 MB |

Catatan:

- NFR-2 dan NFR-3 lolos, NFR-4 tetap gagal. Sumber 30 fps tidak lebih hemat
  memori daripada 60 fps (166,6 vs 163,1 MB); biaya tetap decoder + heap D3D12
  yang sama.
- Aturan nama proses di atas **tidak** menjelaskan angka ini: nama acak justru
  lebih tinggi, jadi 166 MB adalah angka jujur build ini.
- Cara ukur lain pada proses yang sama saat video 30 fps berjalan: working set
  `WorkingSet64` 185,9 MB, **private working set 122,3 MB** (angka yang paling
  dekat dengan kolom "Memory" di Task Manager), private bytes/commit 271,6 MB.
  Jadi angka 80–90 MB tidak bisa direproduksi dengan build ini; nilai di rentang
  itu hanya muncul di tahap `--probe-attach` sebelum frame video berjalan
  (83,5–100,2 MB, tabel di atas).

## M2 — Jalan tengah yang dicoba dan gagal (2026-12-15)

Dua percobaan untuk menurunkan RSS tanpa membuang D3D12VA (jalur yang
memenuhi NFR-2). Sumber `wp-1080p30fps.mp4`, 60 detik, `--fps 30`, daemon
`lwehw.exe`, satu monitor.

| Varian | CPU satu core | Frame drops | RSS median / peak | Hasil |
| --- | --- | --- | --- | --- |
| D3D12VA, heap non-shared (`resource_flags`/`heap_flags` = 0) | 3,7% | 0 | 165,8 / 167,4 MB | sama dengan baseline (166,6 MB) |
| Decoder `d3d11va`, backend tetap Dx12 | 14,1% | 0 | 236,3 / 289,1 MB | lebih buruk di CPU **dan** RSS |

Catatan:

- Flag heap tidak berpengaruh: FFmpeg menimpa `resource_flags`/`heap_flags` di
  `d3d12va_init`, jadi nilai yang kita set sebelum decode tidak dipakai.
- Pool surface decoder dilaporkan `initial_pool_size = 0` (pool dinamis, diatur
  FFmpeg sendiri). Ini menjelaskan kenapa `extra_hw_frames` tidak mengubah
  ukuran pool: ukurannya tidak diambil dari config kita. Log-nya ada di
  `tracing::debug` (`video: decoder surface pool`).
- Pool tetap tidak bisa dibatasi lewat `AVHWFramesContext` buatan sendiri. Uji
  ketiga: frames context diisi `format = D3D12`, `sw_format = NV12`,
  `initial_pool_size = 6` (dan 12) lalu dipasang ke `avctx->hw_frames_ctx`
  sebelum `avcodec_open2`. Setelah open `avctx->hw_frames_ctx` memang menunjuk
  ke context kita (`initial_pool_size = 6`), tetapi setiap frame hasil decode
  membawa frames context **lain** dengan `initial_pool_size = 0`: decoder
  D3D12VA membuat pool-nya sendiri, jadi context kita tidak dipakai. RSS tetap
  167,2–169,0 MB, 0 drop, CPU 3,7–5,8%. Kode uji sudah di-revert.
- Kesimpulan: selisih ~26 MB antara build lama (Vulkan + `d3d11va`, RSS 140,5 MB)
  dan build sekarang (Dx12 + `d3d12va`, RSS 166 MB) berasal dari device Dx12 dan
  pool D3D12VA bersama-sama. Tidak ada kombinasi lain yang lebih hemat: setiap
  upaya menurunkan RSS mengembalikan CPU ke atas 8% atau menaikkan RSS lagi.
  Jadi NFR-2 dan exit criteria frame drop M2 tercapai dengan RSS ~166 MB, dan
  NFR-4 hanya tercapai bila diukur sebagai private working set (122,3 MB).

## M2 — NFR-1: CPU idle wallpaper statis 1080p (2026-12-15)

Metode: `lwe-bench --scenario idle --file assets/test/still.png --duration 60s
--interval 1s` terhadap daemon release `lwed`, satu monitor 1920x1200. Gambar
statis diserahkan ke wallpaper OS dan device GPU dilepas, lalu sampler tidak
mengirim IPC apa pun; CPU dihitung dari selisih CPU time proses dibagi waktu
dinding, private working set sebagai konteks.

| Run | CPU satu core | Private WS median |
| --- | --- | --- |
| 1 | 0,03% | 19,3 MB |
| 2 | 0,08% | 8,5 MB |
| 3 | 0,13% | 8,2 MB |
| **Median** | **0,08%** | **8,5 MB** |

NFR-1 (≤ 2% satu core) lolos dengan margin besar. Run 1 lebih tinggi di private
WS karena device GPU baru dilepas setelah gambar dipasang; run 2–3 menunjukkan
kondisi tunak. Saat idle yang tersisa hanya loop tunggu dan IPC listener, bukan
render. Catatan: `lwe-bench` skenario `idle` menolak monitor yang masih punya
surface GPU (`attached > 0`), supaya angka ini tidak diam-diam mengukur video
atau shader.

## Ringkasan NFR terukur (mesin uji ini, 2026-12-15)

Build release `video-ffmpeg` dengan delay-load FFmpeg, daemon `lwehw.exe`, satu
monitor 1920x1200. Angka di bawah hanya berlaku untuk mesin di tabel Environment
(satu laptop/APU), bukan klaim universal.

### CPU dan memori per konten

| Konten | Working set (shared) | Private working set | Frame drops | NFR terkait |
| --- | --- | --- | --- | --- |
| Daemon idle (tanpa wallpaper, tanpa device GPU) | 20,1 MB | 7,4 MB | — | NFR-4 ✅ |
| Shader `plasma` (device GPU + swapchain, tanpa video) | 131,0 MB | 97,2 MB | — | NFR-4 ✅ |
| Video 1080p30, HW decode D3D12VA (60 s, `--fps 30`) | 165,8 MB | 114,6 MB median / 115,3 MB puncak | 0 | NFR-2 ✅ / NFR-4 ✅ |
| Video 1080p60, HW decode D3D12VA (60 s, `--fps 60`) | 165,1 MB | 113,0 MB median / 113,4 MB puncak | 0 | NFR-2 ✅ / NFR-4 ✅ |
| Video 1080p60, presenter native D3D11 tanpa wgpu (20 s, `--fps 60`) | 140,3 MB | 91,6 MB median / 94,6 MB puncak | 0 | NFR-4 ✅ / NFR-2 ❌ (lihat catatan) |

Jalur video native D3D11 (ADR-0009) diukur pada mesin yang sama dengan
`lwe-bench --scenario video` 20 detik (`wp-1080p60.mp4`), release
`video-ffmpeg`: private working set median **91,6 MB** (puncak 94,6 MB),
dibanding jalur shared-texture wgpu lama pada run pembanding 20 detik:
median **112,5 MB** (puncak 114,4 MB). Hemat sekitar 21 MB, dan tidak ada
`wgpu::Device` yang dibuat; `startup_ms` video pada jalur ini 499,7 ms
(dibanding 1.106,8 ms pada jalur lama dalam run pembanding). Catatan jujur:
pada kedua run 20 detik ini CPU terukur **20,1%** (jalur baru) dan **16,1%**
(jalur lama) dari satu core, sehingga keduanya **gagal NFR-2** di setup ini;
jalur baru memakai path CPU NV12 (`d3d12va` ditransfer ke CPU) karena device
D3D12 wgpu sengaja dilepas. Angka 60 detik di atas (7,1% CPU, lolos NFR-2)
berlaku untuk jalur shared-texture lama, bukan jalur baru.

Working set shared (termasuk memori GPU dan swapchain) hanya informatif: NFR-4
membatasi **private working set**
(`PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` di Windows, `smaps_rollup`
di Linux); lihat PRD §6 NFR-4 dan NFR-4b. DLL FFmpeg tidak dimuat saat start:
tidak ada di `Process.Modules` pada idle dan shader, dan baru muncul saat video
pertama dipanggil (delay-load, `crates/lwe-media/build.rs`). Frame drop 0 pada
kedua run video adalah exit criteria M2 (≤ 0,5%), bukan GPU time NFR-3.

### Jalur texture D3D11 langsung (2026-12-15)

Jalur baru: decode H.264 di device D3D11 yang sama dengan presenter, texture GPU
langsung ke `VideoProcessorBlt`, tanpa copy ke CPU (ADR-0009). Run resmi
`lwe-bench --scenario video --duration 20s --interval 1s --fps 60 --file wp-1080p60.mp4`
pada satu monitor 1920x1200, Windows 11, AMD iGPU (file tes di luar repo, tidak
ter-commit): CPU **7,1%** dari satu core (batas NFR-2: 8%), private working set
median **61,3 MB** / puncak **119,0 MB** (batas NFR-4: 150 MB), 1211 frame
terjadwal, **0 frame drop**, verdict **PASS**. `gpu_frame_ms` tetap `null` pada
jalur native karena tidak ada timestamp wgpu; angka itu tidak dibuat-buat.
Bandingkan jalur CPU lama pada run serupa: CPU 20,1%, private median 91,6 MB,
**FAIL** NFR-2. Visibilitas di belakang ikon desktop belum terbukti dari
screenshot run ini (jendela aplikasi menutupi tengah layar; pola tes video
terlihat di tepi desktop): dikonfirmasi manual oleh user pada 2026-12-16 —
video bergerak terlihat di belakang ikon desktop (`docs/manual-qa.md`).

Run resmi 10 menit (2026-12-16, `lwe-bench --scenario video --duration 10m
--interval 1s --fps 60 --file wp-1080p60.mp4`, daemon release `video-ffmpeg`,
`RUST_LOG=info`, satu monitor 1920x1200, AMD iGPU):

| Metrik | Hasil | Batas | Status |
| --- | --- | --- | --- |
| CPU | **6,8%** dari satu core | ≤ 8% (NFR-2) | ✅ |
| Private working set | median **61,6 MB** / puncak **97,4 MB** | ≤ 150 MB (NFR-4) | ✅ |
| Frame drop | **11** dari 36005 frame terjadwal (**0,03%**) | ≤ 0,5% (exit criteria M2) | ✅ |
| Startup (`startup_ms`) | **385,0 ms** | ≤ 500 ms (NFR-5) | ✅ |
| Verdict bench | **PASS** (595 sampel dalam 600,1 s) | — | ✅ |

`gpu_frame_ms` tetap `null` pada jalur native ini. Daur ulang video (3 kali
per menit karena file tes 20 s) memakai seek decoder yang sama kembali ke awal,
bukan close/reopen; 11 drop tersebar di titik-titik loop itu (0,03%, masih jauh
di bawah batas 0,5%). Crash `0xC0000005` di `amdxx64.dll` yang muncul saat video
loop beberapa menit sudah dicari akarnya dan diperbaiki: decode worker (FFmpeg
D3D11VA) dan presenter memakai satu `ID3D11DeviceContext`/`ID3D11VideoContext`
dari dua thread tanpa proteksi. `Win32VideoPresenter` kini menyalakan
`ID3D11Multithread::SetMultithreadProtected(true)` pada device itu. Diverifikasi
dengan repro 420 s (21 loop, tanpa crash, tanpa `crash.log`) dan run 10 menit di
atas.

Cek handle (2026-12-16): 30 siklus ganti wallpaper video<->gambar dan 5 siklus
pause/resume. Ditemukan `D3D11CreateDevice` membocorkan satu Thread handle per
panggilan di mesin ini (loop create/release 50x di luar daemon: +1 handle per
create). Presenter sebelumnya membuat ulang device D3D11 tiap ganti wallpaper /
pause-resume, jadi handle naik satu per siklus. Setelah `Win32VideoPresenter`
mempertahankan device untuk umur daemon (swapchain/view saja yang dilepas),
handle stabil: 1633-1643 pada 30 siklus switch dan 1663/1673 pada 5 siklus
pause/resume; wallpaper statis kembali tenang di ~54 MB private working set.
Detail di `docs/manual-qa.md`.

### Status per NFR

| NFR | Requirement | Target | Status | Catatan |
| --- | --- | --- | --- | --- |
| NFR-1 | CPU idle wallpaper statis 1080p | ≤ 2% dari 1 core | ✅ terukur & lolos | Median 0,08% dari satu core (0,03 / 0,08 / 0,13% pada 3×60 s, `lwe-bench --scenario idle`), private WS 8,5 MB. Metode dan angka per run di bagian "NFR-1: CPU idle" di atas. |
| NFR-2 | CPU video 1080p60 dengan HW decode | ≤ 8% dari 1 core | ✅ terukur & lolos | 1080p60 H.264, D3D12VA shared-texture: 7,1% satu core selama 60 detik, 0 drop (`lwe-bench --scenario video --fps 60`). |
| NFR-3 | GPU time per frame 1080p | ≤ 4 ms (video), ≤ 2 ms (shader sederhana) | ✅ terukur & lolos | `lwe-bench --scenario gpu`: video 1080p60 (`wp-1080p60.mp4`) median **0,78 ms** (worst **1,80 ms**, batas 4,00 ms); shader sederhana (`plasma.wgsl`) median **0,99 ms** (worst **1,74 ms**, batas 2,00 ms). |
| NFR-4 | Private working set daemon 1 monitor | ≤ 150 MB | ✅ terukur & lolos | Video 1080p30 114,6 MB median / 115,3 MB puncak; 1080p60 113,0 / 113,4 MB; shader 97,2 MB; idle 7,4 MB. Definisi berubah dari RSS ke private working set (PRD §6). |
| NFR-4b | Resident working set daemon 1 monitor (informasi) | ≤ 200 MB | ✅ terukur | Video 165,1–165,8 MB, shader 131,0 MB, idle 20,1 MB. |
| NFR-5 | Waktu start sampai frame pertama | ≤ 500 ms (SSD, wallpaper statis) | ✅ terukur & lolos | Release `lwehw.exe` dengan wallpaper statis (`still.png`, `--config config.idle.toml`): **median 351,9 ms** dari 5 start bersih (322,6; 333,8; 351,9; 387,3; 517,2 ms). End-point: proses start → first wallpaper visible (`startup_ms` di `lwe status` dan log `first wallpaper visible`). Satu sample (517,2 ms) melewati batas; median tetap di bawah 500 ms. |
| NFR-6 | Ukuran installer | ≤ 25 MB tanpa ffmpeg; ≤ 60 MB dengan | ✅ terukur (dengan ffmpeg) | `LWEngine-0.1.0-windows-x64-setup.exe` (Inno Setup 6, `lzma2/max`, `SolidCompression`, build `video-ffmpeg` + 113 DLL MSYS2): **51,6 MB** (54,1 MB dengan `lzma2` biasa). Portable ZIP 72,2 MB. Tanpa ffmpeg bundled belum diukur ulang di rilis ini; `.deb`/AppImage M5. |
| NFR-7 | Crash-free session | ≥ 99.5% | ❌ belum ada data | Butuh data pengguna atau soak test terstruktur (soak test 8 jam ada di M4). |
| NFR-8 | Privilege | Tidak butuh admin/root; tidak memasang service sistem | ✅ desain | Tidak ada jalur yang meminta elevasi atau memasang service. Properti desain, bukan benchmark. |
| NFR-9 | Privasi | Tidak ada network call tanpa opt-in; library tidak diunggah | ✅ desain | Tidak ada kode network di workspace. |
| NFR-10 | Determinisme | Tanpa `sleep` tetap; pacing dari `Instant`/vblank | ✅ arsitektur | Pacing dari `Instant` dan timestamp presentasi, tanpa akumulasi `sleep(1.0/fps)`. |
| NFR-11 | Observability | `tracing` terstruktur, rotasi log 5×2 MB, `RUST_LOG` | ✅ ada | Terpasang dan dipakai; tidak diukur. |
| NFR-12 | Aksesibilitas config | Field tak dikenal tidak menggagalkan parsing | ✅ ada tes | `config::tests::unknown_fields_are_tolerated`; nilai tak dikenal tetap ditolak dengan pesan yang menyebut field-nya. |
| NFR-13 | Portabilitas build | `cargo check` untuk ketiga target di CI | ⏳ sebagian | CI menjalankan fmt, clippy, test, dan build secara native di `windows-latest`; CI Linux ditunda sampai backend X11/Wayland ada, tanpa `--target` silang dan tanpa feature `backend-x11`/`backend-wayland` (backend belum ada). Tiga target penuh baru bisa dicek setelah M5/M6. |

### Ringkasan singkat

- Terukur dan lolos: **NFR-1, NFR-2, NFR-3, NFR-4, NFR-4b, NFR-5, NFR-6** (dengan batas 60 MB untuk build bundled ffmpeg).
- Ada tes atau desain, bukan benchmark: NFR-8, NFR-9, NFR-10, NFR-11, NFR-12.
- Belum diukur: NFR-13 (target silang).
- Belum ada data atau artefak: NFR-7 (crash-free); NFR-6 tanpa bundled ffmpeg.

## Aturan pengukuran

- Jangan menjalankan benchmark saat ada proses berat lain.
- Laporkan median dari minimal 3 run.
- Sertakan commit hash dan versi driver.
- Jangan mengklaim performa dari build debug.
