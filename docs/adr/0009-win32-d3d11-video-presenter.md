# ADR-0009 — Native Win32 video presentation via D3D11 VideoProcessor + DXGI SwapChain

- Status: accepted (M2)
- Date: 2026-12-15
- Requirements: FR-2.2, NFR-3, NFR-4, INV-1, INV-3

## Context

On the default subprocess video path (`ffmpeg` -> NV12 frames -> `lwe-render`
`wgpu` DX12), `lwed` uses ~308.8 MB Private Working Set (~363.3 MB Commit) for
1080p60 playback on the AMD integrated-GPU test machine, largely because `wgpu`
on D3D12 brings D3D12 residency, `naga` shader compilation, and staging upload
buffers on top of the driver's base allocation.

Like ADR-0007 (which avoided creating a `wgpu::Device` for still images), a
video frame decoded to NV12 does not need a general-purpose WebGPU/WGSL
pipeline to be converted to RGB and scaled to the monitor's `Fit` mode. Windows
provides `ID3D11VideoProcessor` + `IDXGISwapChain1` (`DXGI_SWAP_EFFECT_FLIP_DISCARD`)
natively in Direct3D 11, which performs NV12 -> BGRA color-space conversion and
source/destination cropping/scaling in a single hardware pass.

## Decision

Add an optional native video presentation path on `DisplayBackend`:

- `DisplayBackend::present_video_nv12(handle, frame)` accepts an NV12 frame
  (`width`, `height`, `y`, `y_stride`, `uv`, `uv_stride`, `fit`) and returns
  `Ok(true)` when the backend presented it natively, or `Ok(false)` when the
  backend has no native video presenter (e.g. `headless`, or future Linux
  backends before they implement one).
- `win32` implements this using a lazy `ID3D11Device` + `ID3D11VideoDevice` /
  `ID3D11VideoContext` + per-surface `IDXGISwapChain1` (`DXGI_SWAP_EFFECT_FLIP_DISCARD`)
  and `ID3D11VideoProcessor`.
- `lwe-daemon` tries `backend.present_video_nv12(...)` first for decoded NV12
  frames; if `Ok(true)`, it avoids creating a `wgpu::Device` altogether (and
  drops any idle `wgpu::Device` if one existed). WGSL shaders and `SharedFrame`
  (D3D12VA zero-copy) continue to use `lwe-render` (`wgpu`) as before.
- On `destroy_surface` / `SetPaused(true)` / `clear`, the backend releases its
  D3D11 video presenter / swapchain resources cleanly (INV-11).

## Consequences

- `lwe-platform` adds `Win32_Graphics_Direct3D`, `Win32_Graphics_Direct3D11`,
  `Win32_Graphics_Dxgi`, and `Win32_Graphics_Dxgi_Common` from the already
  pinned `windows = "0.61"` crate (no new external dependencies).
- `lwe-core` remains OS-agnostic (INV-2); `lwe-platform` remains independent of
  `lwe-render` and `lwe-media`.
- Video playback on Windows without `video-ffmpeg` no longer pays `wgpu` +
  D3D12 overhead, lowering active video RAM usage.
