# ADR-0004: Win32 desktop attachment

- Status: Accepted
- Date: 2026-12-12

## Context

A wallpaper window must render behind the desktop icons, must never appear in
Alt+Tab or the taskbar, and must survive `explorer.exe` restarts. Windows has no
public API for this; every wallpaper engine relies on undocumented shell
behavior. M1 needs one design, documented, that degrades predictably.

Observed behavior on Windows 11 26100:

- `Progman` exists, but the window that sits *behind* its icons is the `WorkerW`
  that is a **sibling following** the `WorkerW` hosting `SHELLDLL_DefView`.
  Sending `0x052C` to `Progman` makes Explorer spawn it.
- The layout differs across builds and after a shell restart, so the `WorkerW`
  is looked up on every attach, never cached.
- Explorer destroys the parented child window when it exits. The `wgpu` surface
  for that window then becomes invalid and any `configure` on it is a validation
  error (a panic under wgpu's default error handler).
- The first `wgpu` adapter (Vulkan on the test machine) could create a surface
  for the `HWND` but could not present to it; `Dx12` on the same GPU could.

## Decision

- **Parent window**: find the window that hosts `SHELLDLL_DefView` and
  `SetParent` a `WS_CHILD` window into it, inserted right after the icon view.
  Sending `0x052C` to `Progman` first asks Explorer for the classic layout, where
  that host is a top-level `WorkerW`; Windows 11 24H2 ignores it and keeps
  `SHELLDLL_DefView` in `Progman`, which is then the parent. See the 2026-12-13
  update below. The lookup is repeated on every attach/rebuild.
- **Window styles**: `WS_CHILD | WS_VISIBLE`, `WS_EX_NOACTIVATE |
  WS_EX_TOOLWINDOW`, no caption, no `SetForegroundWindow`. `ShowWindow` uses
  `SW_SHOWNOACTIVATE`.
- **Shell watchdog**: `poll_events` probes the desktop host at most every 500 ms
  while idle (paused for 2 s after activity). Losing the shell emits
  `DisplayEvent::ShellRestarted`; the daemon drops every surface, destroys the
  old windows, and rebuilds.
- **Attach retries**: after a shell restart the host can take a full second to
  reappear, so a failed attach is retried with backoff (250 ms → 2 s cap)
  instead of waiting for a display event that may never come.
- **Dead surfaces**: `NativeWindow::is_alive()` is checked before `configure`
  and before presenting. A dead window is not an error; the daemon rebuilds it.
  The daemon only resizes a surface when the monitor's size actually changed, so
  a per-frame `configure` cannot race with Explorer teardown.
- **Adapter selection**: surfaces are created first, then the adapter is chosen
  with `compatible_surface`. If the current adapter cannot present, the renderer
  rebinds (falling back to the software adapter) and existing targets are
  reconfigured; the daemon re-uploads cached content for every monitor.

## Update 2026-12-13 — Windows 11 24H2

The original lookup ("take the next top-level `WorkerW` after the host") is wrong
on 24H2: `SHELLDLL_DefView` stays a child of `Progman`, no `WorkerW` is spawned
for the wallpaper, and the empty top-level `WorkerW` windows all sit *below*
`Progman` in the z-order. A window parented to one of them is drawn where nothing
can see it — the desktop kept showing the user's wallpaper.

Measured window tree on 24H2: `Progman` → `SHELLDLL_DefView` (icons),
`SysListView32`, `SysHeader32`, then a full-size `WorkerW` child that paints the
wallpaper. The parent is now the host of `SHELLDLL_DefView` (`Progman` here) and
the window is inserted right after it, above the wallpaper painter and below the
icons. Video is verified visible behind the icons after the change.

GDI content in that window does not show, even though `WM_PAINT` arrives: the
shell's wallpaper is composed above the window tree. Still images therefore use
the OS wallpaper API (ADR-0007).

## Consequences

- We depend on undocumented Explorer internals; a Windows update can break the
  `WorkerW` lookup. The failure mode is a logged `warn` and a retried attach, not
  a crash.
- Re-parenting happens on every shell restart, so memory and handle churn must
  stay flat over a 2 hour soak (`docs/manual-qa.md`).
- **Deviation from `docs/PRD.md`**: per-monitor DPI awareness V2 is set at
  runtime (`SetProcessDpiAwarenessContext`) because the daemon has no manifest
  yet. When it fails (`0x80070005`, already set by the host) we log at `debug`
  and continue. Shipping a manifest is tracked for M3.
- **Deviation**: AVIF is not decoded yet; only PNG, JPEG, and WebP load. The
  format list in the PRD stays aspirational until `lwe-media` gains the codec.
- Monitor IDs are `CONNECTOR:0x<FNV-1a-64>` as decided in ADR-0003.

## Alternatives considered

- **`Progman` as parent** (`_XROOTPMAP`-style): icons and folder view draw over
  the child on many builds; it is the fallback when no `WorkerW` is found.
- **Detecting the shell by `IsWindow` on the cached parent**: handles are reused
  by Windows, so a stale handle can silently point at a different window.
  Re-enumerating by window class is cheaper to reason about.
- **`panic = "abort"`-free catch of wgpu validation errors**: wgpu panics in its
  default error handler; checking window liveness before touching the surface
  avoids the error entirely, which is simpler than catching it.
- **Persisting render state across shell restarts**: forbidden by INV-3 and
  INV-4; the daemon's cache is the source of truth and re-uploads on attach.
