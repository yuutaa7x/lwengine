# ADR-0010: GUI Stack — eframe/egui

**Date:** 2026-12-16
**Status:** Accepted

## Context

LWEngine needs a GUI application (FR-5.6, FR-5.7) to provide a settings window, tray icon, drag-and-drop, and preview thumbnails. The choice of GUI stack was open question #1 in PRD.md.

## Decision

Use **eframe/egui** (native Rust, pure Rust, no Node toolchain) as the GUI stack.

## Alternatives Considered

### Tauri 2 (web UI)
- **Pros:** Rich web-based UI with HTML/CSS, mature ecosystem, hot reload.
- **Cons:** Requires Node.js toolchain for development, adds webview dependency, larger binary size, more complex build.

### Iced
- **Pros:** Pure Rust, Elm architecture, modern.
- **Cons:** Less mature ecosystem, fewer examples, smaller community.

### egui / eframe
- **Pros:** Pure Rust (no Node toolchain), immediate-mode GUI (simple mental model), matches existing wgpu stack, small binary, active development.
- **Cons:** Less polished look compared to web-based UI, immediate-mode can be less efficient for complex UIs.

## Rationale

1. **Pure Rust:** No additional toolchain (Node.js) required for development or build.
2. **Matches existing stack:** wgpu is already a dependency; eframe uses wgpu by default.
3. **Simplicity:** Immediate-mode GUI is straightforward to implement and maintain.
4. **Binary size:** Minimal overhead compared to webview-based solutions.

## Consequences

- GUI is a standalone binary (`lwe-gui`) that communicates with the daemon via IPC.
- Tray icon integration requires the `tray-icon` crate (Windows-focused).
- Settings window uses egui's immediate-mode patterns.
- Drag-and-drop and thumbnail generation will be implemented as features are added.
- The GUI is currently a basic skeleton; full functionality (tray, settings, drag-drop, thumbnails) will be added incrementally.

## References

- PRD.md open question #1 (GUI stack)
- FR-5.6 (GUI settings window)
- FR-5.7 (GUI drag-and-drop, preview thumbnails)
- ROADMAP.md M3 (tray icon, GUI)