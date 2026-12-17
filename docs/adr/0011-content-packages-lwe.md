# ADR-0011 — Content packages use `.lwe`

- Status: accepted (M4)
- Date: 2026-12-17
- Requirements: FR-2.5

## Context

FR-2.5 asks for a content package: one wallpaper can ship several files (a
shader, textures, an image, or a video) without loose files in the library.
The PRD originally called the format `.lwp`. The CLI binary is `lwe`, so the
package extension is `.lwe` to match the product name.

## Decision

- A `.lwe` file is a zip archive with `manifest.toml` at the root.
- `manifest.toml` has `format = 1`, optional `name`, `kind` (`shader`, `image`,
  or `video`), and `entry` (relative path inside the archive).
- Config and CLI use the `package:` source prefix: `package:aurora.lwe`.
- The loader extracts the archive to `packages/<hash>` in the cache directory,
  then loads the entry through the existing shader/image/video path.
- Extraction rejects absolute paths, `..`, backslash separators, more than 4096
  entries, a manifest over 64 KB, or more than 512 MB uncompressed. The cache
  key includes the archive path, size, and modification time, so an edited
  package extracts again.
- The library index treats `.lwe` files as `package`.

## Consequences

- Packages reuse the existing decode and render paths; no new runtime format.
- Shader texture inputs (FR-2.4) are not implemented yet, so extra assets are
  extracted and available but not sampled by the renderer.
- A video inside a package is extracted before probing, which costs disk space
  in the cache directory; video packages are still supported.
- `.lwp` is not accepted as an alias; this is the first release with the format.
