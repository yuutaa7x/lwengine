//! Opt-in update version comparison and release metadata helpers (ADR-0013).
//!
//! Keeps `lwe-core` free of network and OS-specific crates (INV-2, NFR-9).
//! Callers only perform network checks when `[updates] enabled = true` or when
//! the user explicitly triggers an update check.

/// Parse a `major.minor.patch` version string (with optional leading `v`).
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim().strip_prefix('v').unwrap_or(version.trim());
    // Strip any pre-release or build metadata suffix (e.g. `-beta.1`).
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Verify a lowercase hex SHA-256 hash against a `SHA256SUMS.txt` document.
pub fn expected_sha256(sums_text: &str, filename: &str) -> Option<String> {
    sums_text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == filename && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(hash.to_ascii_lowercase())
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_with_or_without_v_prefix() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.0", "invalid"));
    }

    #[test]
    fn finds_sha256_for_matching_filename() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!("{hash}  LWEngine-0.2.0-windows-x64-setup.exe\n");
        assert_eq!(
            expected_sha256(&sums, "LWEngine-0.2.0-windows-x64-setup.exe").as_deref(),
            Some(hash)
        );
        assert!(expected_sha256(&sums, "other.exe").is_none());
    }
}
