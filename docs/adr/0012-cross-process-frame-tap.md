# ADR-0012 — Cross-process frame tap for WacOS

- Status: accepted
- Date: 2026-12-18
- Requirements: FR-1.4, NFR-1, NFR-5

## Context

WacOS shows its own compositor surfaces (Dock, menubar, panels) over the
desktop and needs the live LWEngine wallpaper as the bottom layer behind its
glass material. WacOS cannot capture the `LWEngineWallpaper` child window
reliably, and static desktop-wallpaper fallback drops the animation.

WacOS and LWEngine run in separate processes. A raw `HANDLE` written into
shared memory is only valid in the producer process, so the consumer cannot
open it directly.

## Decision

- LWEngine publishes a non-blocking frame tap on Windows:
  - two named D3D11 BGRA8 shared textures (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE`)
    created with `IDXGIResource1::CreateSharedHandle` and fixed names
    `Local\LWEngine.FrameTap.v1.Slot0` and `...Slot1`;
  - one named file mapping `Local\LWEngine.FrameTap.v1` with a 32-byte header:
    magic `u32`, version `u32`, active `u32`, width `u32`, height `u32`,
    format `u32`, sequence `u64` at byte offset 24.
- The renderer imports both named slots on the wgpu DX12 device through
  `ID3D12Device::OpenSharedHandleByName` + `OpenSharedHandle`. The producer
  writes the finished surface frame into slot `sequence % 2` before
  `Present`, then publishes `sequence` with release ordering. Consumers read
  `active` and `sequence` with acquire ordering and open the matching slot by
  name with `ID3D11Device1::OpenSharedResourceByName`.
- The native D3D11 video presenter mirrors its back buffer into the same ring
  before `Present`, so video wallpapers do not fall back to wgpu.
- The mapping header is hidden (`active = 0`) on pause, detach, shell rebuild,
  GPU release, and shutdown. Consumers fall back to their own wallpaper after
  a short stale timeout.
- Each slot is synchronized with an `IDXGIKeyedMutex` (key = sequence written
  to that slot). The producer tries the previous key with a short timeout and
  skips the tap frame when a consumer is still reading, so the video render
  loop stays non-blocking.

## Consequences

- The frame tap costs one extra GPU copy per published frame.
- WacOS reads the live frame through the shared texture instead of WGC or
  screen capture of the child wallpaper window.
- Linux/macOS backends keep the default no-op trait methods.
- Cross-process consumers must use the documented names and header layout;
  this is a versioned private contract (`v1`).
- A consumer that stalls for more than one frame interval only misses tap
  updates; it never reads a slot while the producer is copying into it.
