# AGENTS.md

Instructions for AI coding agents and human contributors working on **LWEngine**.

Read order: this file → `docs/PRD.md` (requirements, IDs) → `docs/ROADMAP.md` (current milestone).

---

## 1. What this project is

A live wallpaper engine in Rust. Wallpapers render behind desktop icons and windows: Windows 10/11 first, then Linux X11, then Wayland (wlroots, then GNOME/KDE). Three binaries: `lwed` (daemon, owns displays and render loop), `lwe` (CLI client, talks over local IPC), and `lwe-gui` (eframe/egui settings window and tray icon, also an IPC client).

**Current state: M2 done (2026-12-16); M3 in progress.** The 4K60 mid-range GPU check moved to M4 because the test machine cannot run 4K60. The workspace builds and runs: config,
logging, path resolution, IPC (named pipe / Unix socket), CLI, `doctor`, and two
platform backends — `win32` (wallpaper window parented to the desktop shell) and
`headless`. On Windows `lwed` renders an image (PNG/JPEG/WebP, AVIF via ffmpeg),
a video, or a WGSL shader behind the desktop icons, re-attaches after an
`explorer.exe` restart, and downscales content to `[media] max_height`. M3 P0
items landed on 2026-12-16: power rules wired (`SHQueryUserNotificationState`,
WTS session lock, display-power notifications, `GetSystemPowerStatus`),
`lwe autostart on|off|status`, `lwe get`, complete `lwe doctor` (adapter,
compositor, permissions, ffmpeg, attach), Per-Monitor V2 DPI manifest in
`lwed.exe`, renderer supervisor with backoff + static fallback, and Windows
packaging scripts (portable ZIP + Inno Setup script). Design rationale is in
ADR-0004 (attachment), ADR-0005 (video), ADR-0006 (AVIF) and ADR-0009 (native
video presenter).

Known gaps (do not report these as new bugs):

- Linux is still `headless`; the x11 and wayland backends are M5/M6. M4 is
  Hardening & v1.0 and needs no Linux machine.
- Video decodes through an external `ffmpeg`/`ffprobe` process by default
  (ADR-0005): frames still come back through a pipe (no zero-copy path) unless
  the optional `video-ffmpeg` feature is enabled. `lwe library
  add|remove|list|scan` exists, and the daemon watches the configured library
  folders to keep the cached index fresh. An optional
  in-process path exists behind the `video-ffmpeg` feature (`ffmpeg-next`), with
  hardware decode (D3D11VA/DXVA2/VAAPI) and software fallback.
- NFR-2 is met on the no-copy paths (Windows + `video-ffmpeg` + release build):
  1080p60 measured 6.8% of one core in the official 10-minute bench on the
  native D3D11 texture presenter (ADR-0009). The default subprocess path still
  misses it — 20–22% of one core in total (`lwed` ~14%, `ffmpeg` ~6%) for
  1080p60 with D3D11VA. See `docs/benchmarks.md`.
- Memory is split by content kind (measured, see `docs/benchmarks.md`): a still
  image is handed to the OS desktop wallpaper (`set_desktop_wallpaper`, ADR-0007)
  with no GPU device at all, so NFR-4 is met. Painting the image into our window
  does not work on Windows 11 24H2: the desktop wallpaper is composed above GDI
  child windows. Video on the native D3D11 texture path meets NFR-4 by private
  working set: official 10-minute bench median 61.6 MB / peak 97.4 MB. Resident
  working set is higher because the GPU driver maps shared memory into the
  process when a device exists (NFR-4b reports it for information).
- The zero-copy path assumes one subresource per frame: D3D12VA texture-array
  mode (`AV_D3D12VA_FRAME_FLAG_TEXTURE_ARRAY`) is not handled yet.

- AVIF stills decode through `ffmpeg` in default builds (ADR-0006), so they
  are the only image format that needs it there; on `video-ffmpeg` builds
  (including the Windows release) AVIF decodes in-process. PNG, JPEG, and WebP
  always decode in-process. Tests are in `lwe-media/src/image.rs` with
  `assets/test/still.avif` and `alpha.avif`. GUI thumbnails for all formats go
  through `lwe_media::thumbnail::load_thumbnail` (in-process under
  `video-ffmpeg`, subprocess fallback otherwise).
- Multi-monitor and mixed-DPI setups are untested — only a single-monitor machine
  has been used so far.
- Per-Monitor V2 DPI awareness is embedded via `crates/lwe-daemon/lwed.exe.manifest`
  (FR-3.3); the runtime call stays only as a fallback.
- Windows installer EXE is not built in CI yet: `scripts/package-windows.ps1`
  produces the portable ZIP and compiles `packaging/windows/lwengine.iss` with
  Inno Setup 6 when `iscc` is installed. Inno Setup is not on the test machine.
- `lwe-gui` (FR-5.5, FR-5.6) has a working settings window (Library,
  Settings, Status) with a right-hand panel for the selected wallpaper and a
  single Apply popup; Settings holds Appearance, library folders, Monitors and
  Power & Media. It also has a tray menu. Power & Media saves through
  `toml_edit` to preserve comments/unknown fields and then sends `Reload`.
  Library thumbnails use `lwe_media::thumbnail::load_thumbnail`: PNG/JPEG/WebP
  always decode in-process, and videos/AVIF decode in-process on
  `video-ffmpeg` builds (the Windows release) or through external
  `ffmpeg`/`ffprobe` otherwise (labelled placeholder tile when unavailable).
  The grid is capped at 400 files / depth 4. Tray interactions, the native
  folder picker, and OS drag-and-drop still need a manual QA pass (see
  `docs/manual-qa.md`).
- No code signing, update channel, or updater yet (M3/M4/P2).
- Power rules are unit-tested and smoke-tested with normal desktop state; live
  fullscreen/lock/display-off/battery transitions still need the M3 manual QA pass.

**Language conventions**

- Code, identifiers, commit messages, code comments, and this file: **English**.
- `docs/PRD.md` and `docs/ROADMAP.md`, user-facing docs in `docs/`: **Indonesian**, technical terms may stay English.
- Keep documentation and code in sync in the same PR. A stale doc is a bug.

---

## 2. Ground rules

1. **Work from requirement IDs.** Every change should map to an `FR-*` or `NFR-*` in the PRD, or to an explicit maintenance need. If a requirement is missing, propose an edit to the PRD instead of inventing hidden scope.
2. **Small, reviewable changes.** One concern per PR. Do not reformat unrelated code, do not rename things opportunistically.
3. **Never commit secrets, tokens, signing keys, or wallpapers you do not have rights to.** Test assets belong in `assets/test/` and must be tiny and license-clean.
4. **Ask before:** adding a heavyweight dependency (> ~2 MB of new build time or a C toolchain), changing crate boundaries, changing the on-disk config schema, or adding a platform backend.
5. **Do not scaffold beyond the current milestone.** No speculative crates, no "future" modules behind dead code.
6. **Verification is part of the work.** A change is not done because it compiles; it is done when the relevant checks in §9 pass and its behavior is demonstrated.
7. **When unsure, favor the simpler design and write an ADR** (`docs/adr/NNNN-title.md`) rather than silently choosing.

---

## 3. Repository layout (target)

```
lwengine/
├─ Cargo.toml                 # workspace root, shared lints/profile
├─ rust-toolchain.toml        # pinned stable + components
├─ AGENTS.md
├─ docs/
│  ├─ PRD.md
│  ├─ ROADMAP.md
│  ├─ adr/
│  ├─ benchmarks.md
│  └─ manual-qa.md            # platform checklists that CI cannot cover
├─ crates/
│  ├─ lwe-core/               # config, state machine, policy, scheduling, IPC types
│  ├─ lwe-platform/           # platform trait + backends (only crate allowed `unsafe`)
│  │  └─ src/{win32,x11,wayland,headless}/
│  ├─ lwe-render/             # wgpu device/surface management, pipelines, fit math
│  ├─ lwe-media/              # image + video decode, frame ring, pacing helpers
│  ├─ lwe-daemon/             # binary `lwed`: supervisor, display lifecycle
│  ├─ lwe-cli/                # binary `lwe`: clap commands, IPC client
│  └─ lwe-bench/              # benchmark harness
└─ assets/test/               # tiny, licensed test media
```

**Dependency direction (must not be violated):**

```
lwe-cli ──► lwe-core
lwe-daemon ──► lwe-core ──► (traits only)
    │              ▲
    ├──► lwe-platform
    ├──► lwe-render
    └──► lwe-media
```

- `lwe-core` depends on **no** platform, GPU, or codec crate. It defines traits and data.
- `lwe-platform` may depend on `lwe-core` (for traits/types), never on `lwe-render` or `lwe-media`.
- `lwe-render` takes raw surface handles; it must not import `windows`/`x11rb`/`wayland-client` types.
- Feature flags: `backend-headless` (default) and `backend-win32` exist today. `backend-x11`, `backend-wayland`, and `video-ffmpeg` are added together with their implementations (M5/M6/M2) — do not declare empty flags. Default features must build on Windows **and** Linux.

---

## 4. Toolchain & commands

```bash
# build / test / lint (run all before finishing)
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check

# run
cargo run -p lwe-daemon -- --verbose          # starts `lwed`
cargo run -p lwe-cli -- status --json
RUST_LOG=lwe_core=debug,lwe_render=debug cargo run -p lwe-daemon

# cross-platform compile check (no run)
cargo check -p lwe-platform --target x86_64-pc-windows-msvc
cargo check -p lwe-platform --target x86_64-unknown-linux-gnu

# quality gates (cargo-deny config does not exist yet; add it before enforcing)
cargo deny check
```

CI runs on Windows (`.github/workflows/ci.yml`): format, clippy with
`-D warnings`, tests, and build. Linux CI is deferred until the X11/Wayland
backends land. GPU-dependent tests must be skippable via
`LWE_SKIP_GPU_TESTS=1` and must have a software fallback (lavapipe/Vulkan) where
feasible. After the tests pass on a push to `main`, the same workflow bumps the
patch number from the latest `vX.Y.Z` tag, builds the portable ZIP and setup
EXE, and publishes them to a new GitHub release for that tag. Pushing a `v*`
tag manually builds and publishes that tag instead.

**Toolchain notes**

- `rust-toolchain.toml` pins the `stable` channel plus `rustfmt`/`clippy`.
  MSRV is declared in `Cargo.toml` (`rust-version = "1.85"`), edition 2024.
- Windows MSVC (VS Build Tools) is the primary path. `windows-gnu` also works,
  but `Cargo.lock` pins `socket2` to `0.6.3` because `0.6.6` does not compile for
  `windows-gnu`. Do not bump that pin without testing the GNU host.
- A GNU build with `video-ffmpeg` imports ~113 MSYS2 DLLs and only starts when
  `C:\msys64\mingw64\bin` is on `PATH`. To run the binary on its own, use
  `scripts/bundle-dlls.ps1`; it writes `dist/` with the exes and their DLLs.
  Missing DLLs show up as a Windows `System Error` dialog before `main` runs, so
  no log line is written — check `ldd target/release/lwed.exe` first.
- `wgpu` is pinned to 24.x on purpose (see ADR-0001). Upgrading is its own PR.

---

## 5. Architecture invariants

Treat these as hard constraints; violating one is a bug even if tests pass.

- **INV-1 — `unsafe` is quarantined.** Only `lwe-platform` (and, if unavoidable, a small `lwe-render::surface` module) may use `unsafe`. Every other crate starts with `#![forbid(unsafe_code)]`. Every `unsafe` block needs a `// SAFETY:` comment stating the invariant relied upon.
- **INV-2 — Core is OS-agnostic.** No `cfg(windows)` / `cfg(unix)` in `lwe-core` **except** in the two OS shims: `paths` (directory conventions) and `ipc::transport` (named pipe vs Unix socket). Platform differences elsewhere surface as trait methods or capability flags.
- **INV-3 — One surface per monitor.** Backends create and own surfaces; renderer borrows them. No global render state, no shared GL context assumptions.
- **INV-4 — Config is the single source of truth.** Runtime state (paused, active wallpaper) lives in memory and is not persisted unless the user explicitly asks. Unknown config fields must not fail parsing (forward compatibility); unknown *values* fail with actionable errors.
- **INV-5 — No blocking work on the render thread.** Decode, filesystem, and IPC work happen on workers; frames cross a bounded channel with drop-oldest semantics. Never block the present loop.
- **INV-6 — Everything is cancellable.** Long-running loops take a `CancellationToken` (or equivalent) and exit within 200 ms. No `loop { }` without a cancellation check.
- **INV-7 — Error boundaries.** Libraries use `thiserror` with typed errors; binaries use `anyhow` with context. `unwrap`/`expect`/`panic!` are forbidden in library code except in tests and on proven-impossible invariants (documented). No `panic = "abort"` in release.
- **INV-8 — Least privilege.** Never require admin/root. Never install a system service. Autostart is per-user only.
- **INV-9 — Paths via `directories`.** Config in the platform config dir, cache in cache dir, logs in data dir. Never hardcode `C:\` or `~`.
- **INV-10 — Time is monotonic.** Frame pacing uses `Instant`/vblank, never `sleep(1.0/fps)` accumulation. No wall-clock for durations.
- **INV-11 — Clean shutdown.** On exit: stop decode, release surfaces, join threads, remove IPC endpoint, restore any shell state we changed. No orphan windows or processes.

---

## 6. Platform backend contract

New backends implement the same shape. Keep the trait in `lwe-core` (or `lwe-platform`'s public prelude) and free of OS types.

```rust
/// One monitor as seen by the OS, with an ID stable across reconnects.
pub struct MonitorInfo {
    pub id: MonitorId,          // stable: EDID hash + connector, NOT an index
    pub name: String,           // human readable
    pub size_px: (u32, u32),
    pub scale: f32,             // DPI scale
    pub refresh_hz: Option<f32>,
    pub position: (i32, i32),
}

pub trait DisplayBackend: Send {
    fn monitors(&self) -> Result<Vec<MonitorInfo>>;
    /// Attach the renderer to the given monitor and return a surface handle.
    fn create_surface(&mut self, monitor: &MonitorId) -> Result<SurfaceHandle>;
    fn destroy_surface(&mut self, surface: SurfaceHandle) -> Result<()>;
    fn resize_surface(&mut self, surface: SurfaceHandle, size: (u32, u32)) -> Result<()>;
    /// Called by the daemon loop; drains OS events (hot-plug, shell restart, lock).
    fn poll_events(&mut self) -> Result<Vec<DisplayEvent>>;
    fn capabilities(&self) -> BackendCapabilities;
}

pub enum DisplayEvent {
    MonitorAdded(MonitorInfo),
    MonitorRemoved(MonitorId),
    MonitorChanged(MonitorInfo),
    ShellRestarted,
    SessionLocked,
    SessionUnlocked,
    OcclusionChanged { surface: SurfaceHandle, visible: bool },
}
```

Rules for backend implementations:

- Attach/reattach must be **idempotent** and retried with backoff. Never code an attach as a one-shot at startup.
- Report capability honestly (`can_pause_when_occluded`, `supports_multi_monitor`, ...) and let `lwe-core` degrade.
- Log every state transition at `debug`, every attach failure at `warn` with the OS error code.
- Never block in `poll_events` longer than ~16 ms.

---

## 7. Coding standards

- **Edition 2024**, stable toolchain pinned in `rust-toolchain.toml`. MSRV declared in `Cargo.toml` and enforced in CI.
- `rustfmt` defaults; `clippy` with `-D warnings`. Allowed lints are declared in the workspace `[workspace.lints]`, not sprinkled inline.
- Public items documented with `///`; modules with `//!` explaining the invariant they enforce.
- Prefer newtypes over `bool`/`String` parameters (`MonitorId`, `WallpaperId`).
- Errors: name the failing operation and include the OS error when available. `anyhow::Context` at boundaries: `"attaching surface to WorkerW for monitor {id}"`.
- Logging: `tracing` spans for per-monitor work (`info_span!("monitor", id = %id)`). No `println!` in libraries; CLI output goes through the CLI crate.
- Tests: unit tests next to code, integration tests in `crates/*/tests/`. Test names state behavior (`reattaches_after_shell_restart`), not implementation.
- Config changes require: serde default, validation with a good message, a migration note in `docs/`, and a test that an old config still loads.

---

## 8. Playbooks

### Add a platform backend

1. Add `crates/lwe-platform/src/<os>/` behind a feature flag; declare it in the backend registry.
2. Implement `DisplayBackend` per §6, including `ShellRestarted`/`SessionLocked` events.
3. Add capability reporting and graceful degradation paths.
4. Add headless tests for parsing/ID logic; add steps to `docs/manual-qa.md` for what CI cannot test.
5. Update the platform matrix in `docs/PRD.md` §7 and the roadmap if scope changes.

### Add a content source (new wallpaper type)

1. Define the source → frames interface in `lwe-media` (do not touch the renderer's public API).
2. Implement decode/update logic with bounded buffering and cancellation.
3. Register the `scheme:` prefix in config parsing and `lwe set`.
4. Add a golden-image or timestamp test, plus a fallback path when the source fails.
5. Document supported formats and limitations in the config reference.

### Add a config field

1. `serde` field with `#[serde(default)]` and a doc comment.
2. Validate; return a typed error with the path (`monitor."X".fit`).
3. Include it in `lwe config show` output and config reference docs.
4. Test: valid, invalid, missing, unknown-field tolerance.

### Add a CLI command

1. `clap` subcommand + `--json` output.
2. Add the IPC request/response type in `lwe-core` (versioned) and the daemon handler.
3. Test the round-trip against a fake daemon; ensure non-zero exit codes on failure.
4. Update `docs/quickstart` command table.

---

## 9. Definition of Done

A task is done when all of the following are true:

- [ ] Behavior matches the cited `FR-*`/`NFR-*`; acceptance criteria demonstrated (test, benchmark, or QA step).
- [ ] `cargo test --workspace`, `clippy -D warnings`, `fmt --check` pass on Windows and Linux.
- [ ] New logic has tests; bug fixes have a regression test that fails before the fix.
- [ ] No new `unsafe` outside `lwe-platform`; no new `unwrap` in library code.
- [ ] Performance-sensitive changes include a `lwe-bench` comparison in the PR description.
- [ ] Docs updated: config reference if schema changed, `docs/manual-qa.md` if behavior needs manual verification, roadmap checkbox if a milestone item completed.
- [ ] Clean shutdown verified (no orphan process/window/IPC file).
- [ ] Changelog entry under `Unreleased`.

---

## 10. Do not

- Do not "fix" platform quirks by requiring admin, disabling UAC, or installing services.
- Do not add background network calls, analytics, or update pings without explicit opt-in and an ADR.
- Do not bundle GPL code or media with unclear licensing. `cargo deny` must stay clean.
- Do not hold the GPU device across shell restarts; recreate surfaces instead of leaking them.
- Do not use fixed `sleep` timing for animation or frame pacing.
- Do not modify `Cargo.lock` by hand, and do not bump unrelated dependencies in a feature PR.
- Do not delete or rewrite user-visible config on upgrade; migrate it.
- Do not silence clippy warnings with `#[allow]` at module level to get a build green.
- Do not claim a platform works based on a single machine — record the hardware/compositor in `docs/manual-qa.md`.

---

## 11. Known pitfalls (read before touching these areas)

**Windows / WorkerW**

- The correct parent is the `WorkerW` that is a sibling *behind* the one containing `SHELLDLL_DefView`. Sending `0x052C` to `Progman` spawns it; enumeration is required because the layout differs across builds and after `explorer.exe` restart.
- Explorer can recreate `WorkerW` at any time: resolution change, "Show desktop icons" toggle, shell update. Always verify the parent still exists, and re-parent on `ShellRestarted`.
- Windows 11 24H2 ignores the `0x052C` trick: `SHELLDLL_DefView` stays a child of
  `Progman`, and the empty top-level `WorkerW` windows sit *below* `Progman`, so
  parenting to one of them hides the window. Parent to the window that hosts
  `SHELLDLL_DefView` and insert right after it (`find_shell_host` in
  `crates/lwe-platform/src/win32/mod.rs`).
- On 24H2 GDI content of a child window is invisible on the desktop: the shell's
  wallpaper is a composition layer above the HWND tree. A DXGI swapchain shows
  there, GDI does not. Static images therefore go through the OS wallpaper API.
- Use `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, no caption, and do not call `SetForegroundWindow`.
- Per-monitor DPI awareness V2 must be set in the manifest, not at runtime, or mixed-DPI setups render blurry.
- `wgpu` surface creation from a parented `HWND` works, but the surface must be recreated on resize and after re-parenting. Never cache a surface across an attach cycle.

**Linux / X11**

- Desktop windows need `_NET_WM_WINDOW_TYPE_DESKTOP` **and** `_NET_WM_STATE_BELOW`; some WMs also require override-redirect, which then means you manage stacking yourself.
- Root pixmap tricks (`_XROOTPMAP_ID`) are a fallback for static images only; do not build the animated path on them.
- Under XWayland, `_NET_WM_WINDOW_TYPE_DESKTOP` is not reliably honored — detect and warn.

**Linux / Wayland**

- There is no global wallpaper API. `wlr-layer-shell` is the supported path on wlroots compositors only; GNOME/KDE need shell-side plugins.
- Layer surface must be created per `wl_output`, anchor all four edges, set `keyboard-interactivity = none`, and commit before the first frame.
- A layer surface dies when its output is removed or the compositor restarts — treat surface loss as an event, not an error to retry blindly.

**Media**

- `ffmpeg-next` links against system libraries; build failures usually mean headers or pkg-config paths. Document the requirement and keep `video-ffmpeg` optional so the workspace builds without it.
- Building with `video-ffmpeg` needs `clang` (for bindgen) and FFmpeg dev libraries. On Windows use MSYS2 (`mingw-w64-x86_64-ffmpeg`, `mingw-w64-x86_64-clang`) and set `PATH`/`PKG_CONFIG_PATH`/`LIBCLANG_PATH`. Recent clang (21+) generates an invalid `__tile1024i_str` binding from its AVX-512 headers; `ffmpeg-sys-next` is patched in `vendor/ffmpeg-sys-next/build.rs` via `[patch.crates-io]` to blocklist `__tile1024i` and `__tile1024i_str` until upstream fixes it.
- Decoded frames often have non-tight strides and non-sRGB formats. Copy into a known layout before upload; account for row padding.
- Variable-frame-rate video breaks naive "fps" pacing — use presentation timestamps.

**Testing**

- CI has no real GPU. Guard GPU tests behind a feature/env var and use software Vulkan where available. Do not let a skipped test look like a pass without a warning.
- Golden-image tests are sensitive to driver differences: use perceptual tolerance and pin the renderer version.

---

## 12. Working with users and other agents

- Report progress in terms of milestone items and requirement IDs.
- If you discover that a PRD requirement is ambiguous, state the ambiguity and your chosen interpretation in the PR/response; do not silently pick one.
- If a task needs a decision that changes scope (new backend, new dependency, config break), stop and ask — that is cheaper than reverting a platform layer.
- Prefer showing a command the user can run (`cargo run -p lwe-cli -- doctor`) over describing behavior abstractly.
