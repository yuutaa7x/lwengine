# Test assets

Tiny, license-clean media used by unit tests. Everything here is generated from
synthetic pixels, so it is CC0-1.0 (public domain): no third-party content.

| File | Size | Used by | Provenance |
| --- | --- | --- | --- |
| `still.avif` | 8x6, 432 bytes | `lwe-media` AVIF decode test (FR-2.1) | Gradient-free four-quadrant colour chart, encoded with `avifenc`-compatible libavif (Pillow 13), quality 95, 4:4:4 |
| `alpha.avif` | 4x4 with a transparent half, 487 bytes | `lwe-media` AVIF alpha test | Left half alpha 0, right half alpha 255, lossless AV1 |
| `still.png` | 1920x1080, 3.0 KB | still wallpaper for the NFR-1 idle sample (`lwe-bench --scenario idle --file`) | Single dark colour (RGB 16,24,32) on an 8-bit indexed canvas, written by System.Drawing; synthetic, no third-party content |
| `loop-tiny.mp4` | 96x64, 30 frames @30fps, 3.0 KB | `lwe-media` loop seam timestamp test (`loop_seek_back_has_no_duplicate_or_missing_timestamps`) | Synthetic `testsrc` pattern encoded with `ffmpeg -c:v libx264 -profile:v baseline -g 30`; no third-party content |

Keep new files under a few kilobytes. If a fixture needs a third-party source,
record the origin and license in this table first; assets with unclear licensing
must not be committed (AGENTS.md §2.3).
