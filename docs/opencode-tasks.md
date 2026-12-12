# Tugas untuk agent opencode — pembagian kerja M2

Dokumen ini membagi sisa pekerjaan M2 menjadi **work package** yang tidak
saling menyentuh file yang sama, supaya dua agent bisa bekerja paralel tanpa
konflik merge.

Aturan umum untuk agent opencode:

1. Baca `AGENTS.md` dulu, lalu `docs/PRD.md` dan `docs/ROADMAP.md`. Setiap
   perubahan harus merujuk ke `FR-*`/`NFR-*`.
2. Satu work package = satu branch pendek + satu PR. Jangan kerjakan dua
   package sekaligus.
3. Hanya sentuh file yang tertulis di bagian **File milik** package tersebut.
   File di kolom "File milik Buffy" jangan disentuh — itu zona kerja lain dan
   akan bentrok.
4. Ikuti Definition of Done di `AGENTS.md` §9: `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, update `CHANGELOG.md` di bawah `Unreleased`.
5. **Berhenti dan tanya** sebelum: menambah dependency baru, mengubah schema
   config, atau mengubah `Cargo.lock` di luar dependency baru yang sudah
   disetujui.
6. Akhiri PR dengan laporan singkat: apa yang berubah, perintah yang dijalankan,
   apa yang belum diverifikasi (mis. butuh GPU/`ffmpeg` asli).

---

## Peta kepemilikan file

| Area | Pemilik | File |
| --- | --- | --- |
| Performa video (target CPU M2) | Buffy | `crates/lwe-render/src/video.rs`, `crates/lwe-render/src/video.wgsl`, `crates/lwe-media/src/video.rs` |
| Library CLI + IPC | opencode (OP-1) | `crates/lwe-cli/src/main.rs`, `crates/lwe-core/src/ipc.rs`, `crates/lwe-core/src/ipc/`, `crates/lwe-daemon/src/main.rs` |
| Library watcher + index | opencode (OP-2) | `crates/lwe-media/src/library.rs` (baru), `crates/lwe-media/src/lib.rs` |
| AVIF | opencode (OP-3) | `crates/lwe-media/src/image.rs`, `crates/lwe-media/Cargo.toml` |
| Benchmark harness | opencode (OP-4) | `crates/lwe-bench/src/main.rs` |
| Dokumentasi media | opencode (OP-5) | `docs/quickstart-win.md` (baru), `docs/config-reference.md` (baru), `docs/manual-qa.md`, `README.md` |

Catatan: OP-2 dan OP-3 sama-sama butuh `crates/lwe-media/Cargo.toml`. Jalankan
berurutan (OP-3 dulu karena kecil), jangan paralel satu sama lain.

---

## OP-1 — `lwe library add|remove|scan` (FR-6.7, M2)

**Goal:** perintah library berfungsi end-to-end lewat IPC, dengan output
`--json`.

**Langkah**

1. Tambah tipe request/response library di `lwe-core` (di `ipc.rs` atau modul di
   `ipc/`), versi-kan bersama request yang sudah ada.
2. Tambah subcommand `library` dengan sub-subcommand `add`, `remove`, `list`,
   `scan` di `lwe-cli`, plus flag `--json`.
3. Tangani request di `lwe-daemon`: simpan daftar folder library di memori,
   validasi path (harus ada, harus folder), kembalikan error yang jelas.
4. Exit code non-zero kalau path tidak ada atau IPC gagal.

**Selesai kalau**

- Ada test round-trip terhadap daemon palsu (pola yang sudah dipakai untuk
  `status`/`set`), termasuk kasus folder tidak ada.
- `lwe library list --json` mengeluarkan JSON valid.
- Tabel perintah di `docs/quickstart-win.md` diperbarui (file belum ada — buat kalau memang belum, cukup tabel perintah).

---

## OP-2 — Library watcher + index cache (M2)

**Goal:** daemon tahu saat file wallpaper baru/hilang tanpa scan manual.

**Langkah**

1. Buat `crates/lwe-media/src/library.rs`: index hasil scan (path, tipe,
   ukuran, mtime) yang disimpan di cache dir (lewat `paths`, INV-9).
2. Watcher dengan debounce (mis. 500 ms) yang memancarkan event
   "folder berubah"; TIDAK boleh memblokir thread render (INV-5) dan harus
   berhenti ≤ 200 ms saat cancellation (INV-6).
3. Pakai dependency `notify` **hanya setelah disetujui** (AGENTS §2.4). Jelaskan
   di PR: ukuran tambahan build, target yang terdampak.
4. Index tidak boleh rusak kalau file cache hilang → bangun ulang.

**Selesai kalau**

- Unit test: index disimpan lalu dimuat lagi, dan index korup dibangun ulang
  tanpa panic.
- Test event: file baru di folder yang di-watch memicu satu event setelah
  debounce (boleh pakai `tempfile`, tanpa menjalankan daemon penuh).
- Fallback: kalau watcher gagal start (mis. limit inotify), daemon tetap jalan
  dengan scan manual + log `warn`.

---

## OP-3 — Decode AVIF (known gap M2)

**Goal:** AVIF jadi format gambar yang didukung, menghapus gap di
`CHANGELOG.md` dan `AGENTS.md`.

**Langkah**

1. Cek apakah fitur AVIF dari crate `image` sudah cukup; kalau butuh dependency
   tambahan, ajukan dulu (ukuran build + lisensi).
2. Tambah di `crates/lwe-media/src/image.rs`, ikuti jalur `max_height` (FR-2.9)
   yang sudah ada supaya AVIF juga di-downscale.
3. File AVIF tanpa alpha dan dengan alpha harus sama-sama benar.

**Selesai kalau**

- Ada test decode AVIF kecil di `assets/test/` (ikuti aturan aset: kecil dan
  lisensinya jelas).
- File AVIF korup menghasilkan `MediaError`, bukan panic (FR-3.5).
- `CHANGELOG.md` bagian Known gaps dan `AGENTS.md` §1 diperbarui.

---

## OP-4 — `lwe-bench --scenario video1080p60` (M2)

**Goal:** benchmark video yang bisa dipakai untuk mengukur target CPU/RSS M2.

**Langkah**

1. Tambah `--scenario gradient|video1080p60` (default tetap gradient, jangan
   memecah pemakaian yang ada) dan `--duration` (mis. `10m`, `30s`).
2. Untuk skenario video: buka file lewat `lwe-media`, jalankan pipeline upload
   frame, ukur CPU proses (persen satu core), RSS puncak, dan frame drop.
3. Cetak ringkasan yang mudah dibandingkan antar-run, dan exit non-zero kalau
   file input tidak ada.

**Selesai kalau**

- `--frames` (mode lama) tetap jalan.
- Format laporan didokumentasikan di `docs/benchmarks.md`.
- Kalau `ffmpeg` tidak ada, keluar dengan pesan jelas, bukan panic.

---

## OP-5 — Dokumentasi media (bisa paralel dengan semua package)

**Goal:** dokumen sesuai kode setelah perubahan M2.

**Langkah**

1. Config reference `docs/config-reference.md` (belum ada — buat): `[media]
   max_height`, `hw_decode`, arti nilai `0` dan `auto`, plus batasan ffmpeg
   subprocess (ADR-0005).
2. `docs/manual-qa.md`: langkah cek video loop, HW decode on/off, file korup,
   dan cara mengukur CPU di Task Manager/Process Explorer.
3. README: format video yang didukung + kebutuhan `ffmpeg`/`ffprobe` di PATH.
4. Jangan menulis "berfungsi" untuk hal yang belum diverifikasi di mesin nyata.

**Selesai kalau**

- Semua path perintah yang tertulis di dokumen benar-benar ada di `lwe --help`.
- Bahasa Indonesia untuk dokumen di `docs/`, istilah teknis boleh Inggris.

---

## Yang dikerjakan Buffy (jangan diambil)

- Target CPU M2 di jalur video: staging/upload tanpa alokasi per frame,
  memangkas salinan NV12→RGBA, dan pengukuran ulang.
- Semua perubahan di `crates/lwe-render/src/video*` dan
  `crates/lwe-media/src/video.rs`.

Kalau ada package yang butuh perubahan di file Buffy, tulis kebutuhan itu di PR
description, jangan langsung mengedit.
