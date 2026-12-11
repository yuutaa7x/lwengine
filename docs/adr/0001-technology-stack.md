# ADR-0001: Technology stack

- Status: Accepted
- Date: 2026-12-12
- Deciders: LWEngine maintainers (initial)

## Context

LWEngine must render animated wallpapers on the desktop with low CPU/GPU cost,
ship as a small binary, and support Windows (first) and Linux (X11, then
Wayland). Video, shader, and static image content must share one render path.
The project is written in Rust and must stay buildable on CI without a physical
GPU.

## Decision

| Concern | Choice | Notes |
| --- | --- | --- |
| Language | Rust, stable, MSRV 1.85, edition 2024 | Pinned by `rust-version`; `rust-toolchain.toml` uses the `stable` channel so both MSVC and GNU Windows hosts work |
| GPU API | `wgpu` 24 | DX12/Vulkan/GL behind one API; WGSL for shader wallpapers |
| Window creation | Native backends for the wallpaper surface; `winit` only for the M0 demo example and future settings UI | Parenting an `HWND` / creating a layer-shell surface needs native control |
| Async runtime | `tokio` for IPC, signal handling, and file watching only | The render loop stays synchronous |
| Video | `ffmpeg-next` behind the `video-ffmpeg` feature (M2) | FFmpeg is LGPL when dynamically linked; optional feature keeps the default build light |
| Config | `serde` + `toml` | Stable, diff-friendly |
| Errors | `thiserror` in libraries, `anyhow` at process boundaries | Typed errors inside, context at the edges |
| Logging | `tracing` + `tracing-subscriber` + `tracing-appender` | `RUST_LOG`, daily rotated file, panic hook |
| CLI | `clap` derive | `lwe` and `lwed` share the crate style |

## Consequences

- `wgpu` pulls a large dependency tree and dominates build time; CI caching is
  required. The 24.x API (`request_adapter` returns `Option`, `request_device`
  takes a trace path argument) is pinned deliberately; upgrading needs a
  dedicated PR with a full platform test pass.
- Keeping `winit` out of production binaries avoids its platform surface area
  in the daemon. The demo example is a dev-dependency only.
- FFmpeg remains optional, so a minimal build works on machines without
  development headers. Users who want video install ffmpeg or a bundled build.
- `tokio` never enters the per-frame path; backends must not `block_on` inside
  `poll_events`.

## Alternatives considered

- **`glow` / raw OpenGL**: poor fit for DX12-first Windows and Wayland.
- **`bevy` / `rend3`**: far too heavy for a wallpaper daemon.
- **SDL2**: pulls a C library and gives less control over window parenting.
- **GTK/Qt for UI**: considered later for the settings UI, not for rendering.
