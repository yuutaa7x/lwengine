//! Turn a wallpaper locator into a filesystem path.
//!
//! Locators in config stay short (`video:aurora.mp4`, `image:fallback.jpg`) so
//! users can move their library without rewriting the config. Resolution order:
//!
//! 1. absolute locator → use as-is;
//! 2. each configured library folder, in order;
//! 3. the config directory (so a wallpaper can sit next to `config.toml`).
//!
//! `~` is expanded from `HOME` (Linux) or `USERPROFILE` (Windows).

use std::path::{Path, PathBuf};

use crate::config::WallpaperSpec;

/// Resolve `spec` to an existing file, or explain every path that was tried.
pub fn resolve_locator(
    spec: &WallpaperSpec,
    library: &[PathBuf],
    config_dir: &Path,
) -> Result<PathBuf, ResolveError> {
    let locator = expand_tilde(spec.locator());
    let mut tried = Vec::new();

    if locator.is_absolute() {
        if locator.is_file() {
            return Ok(locator);
        }
        tried.push(locator);
    } else {
        for folder in library {
            let candidate = folder.join(&locator);
            if candidate.is_file() {
                return Ok(candidate);
            }
            tried.push(candidate);
        }
        let candidate = config_dir.join(&locator);
        if candidate.is_file() {
            return Ok(candidate);
        }
        tried.push(candidate);
    }

    Err(ResolveError::NotFound {
        spec: spec.to_string(),
        tried: tried
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
    })
}

/// Expand a leading `~` to the current user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(home) = home {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("wallpaper `{spec}` not found; tried {tried}")]
    NotFound { spec: String, tried: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperSpec;
    use std::str::FromStr;

    #[test]
    fn expands_tilde_with_home() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .expect("tests need a home directory");
        assert_eq!(
            expand_tilde("~/Pictures/a.png"),
            home.join("Pictures/a.png")
        );
        assert_eq!(
            expand_tilde("relative/a.png"),
            PathBuf::from("relative/a.png")
        );
    }

    #[test]
    fn absolute_locator_must_exist() {
        let spec = WallpaperSpec::from_str("image:definitely-missing-xyz.png").unwrap();
        let error = resolve_locator(&spec, &[], Path::new(".")).expect_err("must fail");
        assert!(error.to_string().contains("not found"));
    }
}
