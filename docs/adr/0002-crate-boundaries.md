# ADR-0002: Crate boundaries and dependency direction

- Status: Accepted
- Date: 2026-12-12

## Context

Wallpaper engines grow a tangle of OS-specific, GPU, and codec code. The usual
failure mode is a renderer that knows about `HWND`s, or a config type that
imports `libc`. We want the domain logic testable on any machine and the
platform layer replaceable per compositor.

## Decision

Workspace with one responsibility per crate and a one-way dependency graph:

```
lwe-cli ──► lwe-core
lwe-daemon ──► lwe-core
    │              ▲
    ├──► lwe-platform
    ├──► lwe-render
    └──► lwe-media        (M2)
```

- `lwe-core`: config, monitor identity, policy decisions, IPC message types,
  path resolution, logging setup. No GPU, codec, or window types.
- `lwe-platform`: the `DisplayBackend` trait plus implementations. It owns
  native windows, surfaces, and OS event polling. Only crate allowed to use
  `unsafe`, with `// SAFETY:` comments.
- `lwe-render`: `wgpu` device/pipeline management, fit math, offscreen targets.
  Never imports `windows`, `x11rb`, or `wayland-client`.
- `lwe-media`: frame sources (image/video) behind a bounded-channel contract.
- `lwe-daemon` (`lwed`): supervisor and composition of the above.
- `lwe-cli` (`lwe`): IPC client, configuration commands, diagnostics.
- `lwe-bench`: performance harness, no production code.

`lwe-core` may use `cfg(windows)` only inside `paths` and `ipc::transport` —
the two OS shims that cannot be abstracted without leaking paths/socket types.
Everything else in core is OS-agnostic.

## Consequences

- Adding a compositor backend touches `lwe-platform` only, plus docs and tests.
- Policy logic (pause rules, monitor assignment) is unit-testable everywhere,
  including CI without a desktop.
- Some duplication: the CLI and daemon both call `Config::load`. Accepted; the
  daemon remains authoritative for runtime state, the CLI works offline.
- Feature flags live in `lwe-platform` and `lwe-media` so a minimal build does
  not compile backends or decoders it cannot use.

## Alternatives considered

- **Single crate**: faster to start, but platform `cfg` soup and slow test
  cycles.
- **Separate `lwe-ipc` crate**: rejected for now; the transport is ~200 lines
  and belongs with core's protocol types. Revisit if a third consumer appears.
