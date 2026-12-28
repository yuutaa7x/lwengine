# ADR-0013 — Opt-in update channel, updater contract, and optional code signing

- Status: accepted
- Date: 2026-12-28
- Requirements: NFR-8, NFR-9, FR-7.1

## Context

`AGENTS.md` §10 forbids adding background network calls, analytics, or update
pings without explicit opt-in and an ADR. At the same time, Windows beta/release
users need:

1. A way to opt into an update channel (`stable` or `beta`) without changing
   the default zero-network privacy guarantee (NFR-9).
2. A repeatable code-signing hook in Windows packaging once an OV/EV signing
   certificate is available, without ever committing keys or passwords.

## Decision

### 1. Opt-in `[updates]` config section

Add an optional `[updates]` table to `config.toml` (`crates/lwe-core/src/config.rs`):

```toml
[updates]
enabled = false      # opt-in only; false by default (NFR-9)
channel = "stable"   # "stable" | "beta"
```

- When `enabled = false` (default), `lwed` and `lwe-gui` make **no** network
  requests.
- Unknown values for `channel` fail validation with an actionable error.
- Future updater implementation must fetch release metadata over HTTPS, verify
  `SHA256SUMS.txt` before launching any installer, and never require admin
  rights (NFR-8).

### 2. Optional Windows code signing in packaging

`scripts/package-windows.ps1` accepts optional signing inputs via parameters or
environment variables (`LWE_SIGN_CERT` + `LWE_SIGN_PASSWORD`, or
`LWE_SIGN_THUMBPRINT`). When configured and `signtool.exe` is available, the
script signs `lwed.exe`, `lwe.exe`, `lwe-gui.exe`, and the installer EXE before
generating `SHA256SUMS.txt`. When unset, packaging continues unsigned as before.

## Consequences

- Default builds remain 100% offline with zero new runtime dependencies.
- Old configs without `[updates]` continue to load cleanly.
- Code signing keys and passwords stay strictly outside the repository.
