# ADR-0003: Configuration model

- Status: Accepted
- Date: 2026-12-12

## Context

Users assign wallpapers per monitor, and those assignments must survive cable
reordering, reboots, and app upgrades. Configuration should be editable by hand,
safe to commit to dotfiles, and tolerant of version skew between `lwe` and
`lwed`.

## Decision

- **Format**: TOML at `%APPDATA%\LWEngine\config.toml` (Windows) and
  `~/.config/lwengine/config.toml` (Linux).
- **Precedence**: explicit `[monitor."<id>"]` → `[default]` → built-in defaults.
- **Unknown fields are ignored** so a newer config does not brick an older
  build. Unknown *sources* or invalid values fail with the config path in the
  error (`monitor."X".fit`).
- **Wallpaper references** use `source:locator` (`image:`, `video:`,
  `shader:`). The source prefix is a closed enum; the locator is resolved
  against the library folders and then the filesystem.
- **Monitor identity** is `CONNECTOR:0x<FNV-1a-64 of connector + EDID>`, derived
  by the backend. Indices are never used. Hash collisions are astronomically
  unlikely and non-security-sensitive.
- **Runtime state is not persisted.** Pause state and the active wallpaper live
  in memory; only the user's explicit config is written.
- **Validation** runs on load and via `lwe config validate`; the daemon refuses
  to start with an invalid config but starts with defaults when the file is
  missing.

```toml
[general]
pause_on_fullscreen = true
pause_on_battery_below = 20
library = ["~/Pictures/Wallpapers"]

[monitor."DEL41A2:0x0A1B"]
wallpaper = "video:aurora.mp4"
fit = "cover"

[default]
wallpaper = "image:fallback.jpg"
```

## Consequences

- Renaming or moving a wallpaper file breaks the assignment; M1 adds a library
  index so `video:aurora.mp4` resolves by name.
- Changing the hash input changes every monitor ID. That is a breaking change
  and requires a migration note.
- `pause_on_battery_below = 0` disables the battery rule rather than meaning
  "always pause".
- `fps_cap` was removed: video paces itself by its presentation timestamps and
  animated shaders run at a fixed 60 Hz.

## Alternatives considered

- **JSON**: no comments, worse for hand editing.
- **YAML**: implicit typing pitfalls (`yes`, `on`, version numbers).
- **Per-monitor files**: harder to share and diff.
- **Binary state DB**: opaque, not dotfile-friendly; may still be added for the
  library index cache, not for user config.
