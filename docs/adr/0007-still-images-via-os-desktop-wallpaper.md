# ADR-0007 — Still images through the OS desktop wallpaper

- Status: accepted (M2)
- Date: 2026-12-13
- Requirements: FR-2.1, NFR-4, INV-11

## Context

NFR-4 asks for `lwed` RSS ≤ 150 MB. Measured on the test machine, a video costs
~413 MB because the AMD driver maps ~261 MB into the process the moment a GPU
device exists, before any of our textures. A still image does not animate, so it
should not need a device at all.

The first attempt painted still images into our wallpaper window with GDI
(`StretchDIBits` on the window DC). On Windows 11 24H2 that stays invisible:

- the window is a child of `Progman` (see ADR-0004 and the z-order fix that
  parents it next to `SHELLDLL_DefView`), which is the right place — video shows
  there through a DXGI swapchain;
- `WM_PAINT` is delivered and `BeginPaint` + `FillRect` succeed, yet a solid test
  colour never appears, and neither does the image;
- moving the window to the top of `Progman`, or re-parenting it to the wallpaper
  `WorkerW` child, changes nothing.

So the shell's desktop wallpaper is a composition layer above the GDI content of
the window tree: swapchain (composited) content shows, GDI does not. Painting is
a dead end on this shell, and it was untestable on Windows 10 from here.

## Decision

Hand still images to the OS desktop wallpaper.

- The daemon writes the decoded frame as a PNG into the cache directory and asks
  the backend to show it (`DisplayBackend::set_desktop_wallpaper`).
- `win32` calls `SystemParametersInfoW(SPI_SETDESKWALLPAPER, …, SPIF_SENDCHANGE)`.
  Explorer paints it, the icons stay above it, and `lwed` needs no GPU device.
- Backends without a wallpaper API return `Ok(false)`; the daemon then uploads
  the image to the GPU as before.
- The user's wallpaper is read from the shell at every start, before any
  change, and restored when other content takes over, on `lwe clear`, and on
  clean shutdown (`Drop`). A path cached by an earlier run is never reused, so a
  wallpaper changed while the daemon was stopped is respected.

## Consequences

- A still wallpaper costs 56 MB RSS, 0 MB of process GPU memory, and 0.4% of one
  core: NFR-4 is met.
- `[monitor] fit` no longer applies to still images: the desktop wallpaper uses
  the user's own Windows wallpaper style ("Fill" on a default Windows 11). We do
  not touch the registry key that holds it, because that is user state.
- The desktop wallpaper is global, so with several monitors the same image is
  shown on all of them, and it is restored only when no monitor shows a still
  image.
- While `lwed` runs, the wallpaper Windows shows is our file in the cache
  directory. Deleting that file while running makes Explorer fall back to a
  solid colour.
- If the process is killed without running `Drop`, the wallpaper stays until the
  user changes it or the next start paints a new still image; that start
  captures the wallpaper in use at that moment.
- Crossfade (FR-1.6) keeps the decoded RGBA buffer for the current still image
  so the outgoing image can be uploaded to the GPU for an image-to-image or
  image-to-shader fade. During the fade the image lives on the GPU and the OS
  wallpaper is painted when the fade ends; with `crossfade_ms = 0` or on the
  first image no GPU work happens.
