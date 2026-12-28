//! Opt-in update version comparison and release metadata helpers (ADR-0013).
//!
//! Keeps `lwe-core` free of network and OS-specific crates (INV-2, NFR-9).
//! Callers only perform network checks when `[updates] enabled = true` or when
//! the user explicitly triggers an update check.

use serde::Deserialize;

use crate::config::UpdateChannel;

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

/// One downloadable asset attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

/// Release metadata returned by the GitHub releases API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl Release {
    /// The Windows setup executable asset, if the release includes one.
    pub fn setup_asset(&self) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|asset| asset.name.ends_with("-setup.exe"))
    }

    /// The checksum manifest asset, if the release includes one.
    pub fn sums_asset(&self) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|asset| asset.name == "SHA256SUMS.txt")
    }
}

/// Parse the JSON array returned by `GET /repos/.../releases`.
pub fn parse_releases(json: &str) -> Result<Vec<Release>, String> {
    serde_json::from_str(json).map_err(|error| format!("invalid release metadata: {error}"))
}

/// Pick the newest matching release for `channel`.
///
/// Drafts are ignored. The stable channel ignores prereleases; beta accepts
/// both stable and prerelease versions.
pub fn pick_release(releases: &[Release], channel: UpdateChannel) -> Option<&Release> {
    releases
        .iter()
        .filter(|release| !release.draft && (channel == UpdateChannel::Beta || !release.prerelease))
        .max_by_key(|release| parse_semver(&release.tag_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASES: &str = r#"[
        {
            "tag_name": "v0.9.55",
            "name": "v0.9.55",
            "body": "notes",
            "prerelease": false,
            "draft": false,
            "assets": [
                {"name": "LWEngine-0.9.55-windows-x64-setup.exe", "browser_download_url": "https://example.test/setup.exe"},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.test/SHA256SUMS.txt"}
            ]
        },
        {
            "tag_name": "v0.9.56-rc1",
            "prerelease": true,
            "draft": false,
            "assets": []
        }
    ]"#;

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

    #[test]
    fn parses_releases_and_finds_assets() {
        let releases = parse_releases(RELEASES).expect("sample JSON must parse");
        let stable = pick_release(&releases, UpdateChannel::Stable).expect("stable release");
        assert_eq!(stable.tag_name, "v0.9.55");
        assert_eq!(
            stable.setup_asset().map(|asset| asset.name.as_str()),
            Some("LWEngine-0.9.55-windows-x64-setup.exe")
        );
        assert!(stable.sums_asset().is_some());

        let beta = pick_release(&releases, UpdateChannel::Beta).expect("beta release");
        assert_eq!(beta.tag_name, "v0.9.56-rc1");
        assert!(is_newer_version("0.9.55", &beta.tag_name));
    }
}
