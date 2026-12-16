# Quickstart: GUI Application (lwe-gui)

M3 scope. GUI application for LWEngine wallpaper engine using eframe/egui.

## Installation

Build and run the GUI binary:

```bash
cargo run -p lwe-gui
```

Requires a running `lwed` daemon. Start it first:

```bash
cargo run -p lwe-daemon -- --verbose
```

## Starting the GUI

Run `cargo run -p lwe-gui` to open the native Rust GUI window.

The window has a top bar with tabs:

- **Library** — manage wallpaper folders
- **Monitors** — per-monitor assignment
- **Power & Media** — power rules and media settings
- **Status** — daemon status and statistics

## Using Drag-and-Drop

Drag an image file (PNG, JPEG, WebP) from your file browser and drop it onto the GUI window.

The wallpaper is assigned immediately, and a 128×128 thumbnail preview is shown.

## Tray Icon

The application also runs in the system tray with a right-click menu:

- **Pause** — stop rendering
- **Resume** — resume rendering
- **Open Config** — open the config file location
- **Exit** — close the application

## Stopping

Close the GUI window or right-click the tray icon → **Exit** to shut down cleanly.

## Quality Gates

All workspace checks pass:

- `cargo check --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo fmt --all --check`