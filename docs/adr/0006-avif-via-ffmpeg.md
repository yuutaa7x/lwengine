# ADR-0006 — AVIF stills decode through the `ffmpeg` process

- Status: accepted (M2)
- Date: 2026-12-12
- Requirements: FR-2.1, FR-2.9, FR-3.5, NFR-1

## Context

FR-2.1 lists AVIF next to PNG, JPEG, and WebP, and the PRD says images decode
"via `image`". The `image` crate 0.25 does have an `avif` feature, but it is
**encoder-only**: it pulls `ravif`/`rav1e` to write AVIF, not to read it.

Reading AVIF needs `image`'s separate `avif-native` feature, which depends on
`dav1d` + `mp4parse`. `dav1d-sys` links a **system** libdav1d through
`pkg-config`; it has no vendored build and no feature flags. That would make
every build host install libdav1d headers, and every Windows install ship a
`dav1d.dll` next to `lwed.exe` — a packaging requirement the project does not
have for any other format.

The pure-Rust alternative, `rav1d` 1.1.0, builds on stable for x86_64 but only
exposes a C-style FFI (INV-1 forbids `unsafe` outside `lwe-platform`), needs
`nasm` for its assembly, and is a 10 MB crate that takes about two minutes to
build.

Meanwhile the daemon already requires `ffmpeg`/`ffprobe` for video (ADR-0005),
and the tested machine only has the FFmpeg binaries, no development files.

## Decision

Decode `.avif` stills by running the same local `ffmpeg` binary the video path
uses, and keep the in-process `image` decoder for PNG, JPEG, and WebP.

- `ffprobe -show_entries stream=width,height:stream_tags=title -of json` reports
  the geometry and whether the file carries an alpha plane.
- `ffmpeg -i file -frames:v 1 -f rawvideo -pix_fmt rgba -` writes one tightly
  packed RGBA8 frame to stdout, read whole and validated against
  `width * height * 4`.
- AVIF stores alpha as a second AV1 stream (`title=Alpha`), and ffmpeg keeps the
  two separate: a plain `-pix_fmt rgba` conversion silently returns fully opaque
  pixels. When the probe finds a second stream, the command adds
  `-filter_complex "[0:v:0][0:v:1]alphamerge=shortest=1,format=rgba"`.
- The `[media] max_height` cap (FR-2.9) is applied in-process with the same
  Lanczos resize the other formats use, so fit behaviour is identical.
- File selection is by extension, case-insensitively, matching
  `SUPPORTED_EXTENSIONS`; `LWE_FFMPEG` / `LWE_FFPROBE` still override the binaries.

## Consequences

Good:

- No new crate, no C toolchain, no DLL to ship; the lockfile and build stay as
  they were for images.
- Alpha is preserved, and a corrupt file returns `MediaError::Decode` with
  ffmpeg's message instead of panicking.
- One decoder (and one code path for orientation, colour, and scaling) serves
  still AVIF and video.

Bad:

- AVIF is the only image format that needs `ffmpeg` on `PATH`. PNG/JPEG/WebP keep
  working without it; a missing binary produces the same actionable
  "install FFmpeg and put it on PATH" error as video.
- One process spawn per AVIF load, plus a transient RGBA buffer of
  `width * height * 4` bytes before the cap is applied — the same allocation the
  in-process decoders make.
- A 3840x2160 AVIF takes ~0.19–0.22 s to decode on the test machine (ffmpeg
  9.0.2, software AV1, wall clock including the spawn). That is a one-off cost
  when a wallpaper is set, not per frame.

## Measurements and assets

Test fixtures live in `assets/test/` and are generated from synthetic pixels
(CC0): `still.avif` (8x6, 432 bytes) and `alpha.avif` (4x4, transparent half,
487 bytes). Tests skip with a printed warning when `ffmpeg`/`ffprobe` are not on
`PATH`, so CI without them reports a skip rather than a silent pass.

## Addendum (2026-12-16): in-process AVIF on `video-ffmpeg` builds

Builds with `--features video-ffmpeg` (including the Windows release) no
longer spawn `ffmpeg` for AVIF. `lwe-media` demuxes the AVIF container with
`ffmpeg-next`, decodes the primary and optional `title=Alpha` streams, and
converts to RGBA through a small FFmpeg filter graph so the frame's colour
range and matrix (AVIF is often full-range BT.601) are honoured. The
subprocess path stays for default builds without the feature. Colour
conversion uses FFmpeg's own format negotiation rather than raw `swscale`
defaults, which would assume limited-range video.

## Revisit when

- `image` ships a pure-Rust AVIF decoder behind a feature (no system libdav1d),
  or
- AVIF stills need to decode on machines without FFmpeg (for example a future
  tray/installer that only promises image support).
