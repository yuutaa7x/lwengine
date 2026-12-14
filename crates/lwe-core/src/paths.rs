//! Platform directory resolution.
//!
//! Paths follow the platform conventions documented in the README:
//! - config: `%APPDATA%\LWEngine` (Windows), `~/.config/lwengine` (Linux)
//! - logs:   `%LOCALAPPDATA%\LWEngine\logs` (Windows), `~/.local/share/lwengine/logs` (Linux)
//! - cache:  `%LOCALAPPDATA%\LWEngine\cache` (Windows), `~/.cache/lwengine` (Linux)

use std::path::PathBuf;

use directories::BaseDirs;

#[cfg(windows)]
const APP_DIR: &str = "LWEngine";
#[cfg(not(windows))]
const APP_DIR: &str = "lwengine";

/// Resolved per-user directories for LWEngine.
#[derive(Debug, Clone)]
pub struct ProjectPaths {
    config_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
}

impl ProjectPaths {
    /// Resolve directories for the current user.
    pub fn resolve() -> Result<Self, PathsError> {
        let base = BaseDirs::new().ok_or(PathsError::NoHome)?;
        Ok(Self {
            config_dir: base.config_dir().join(APP_DIR),
            data_dir: base.data_local_dir().join(APP_DIR),
            cache_dir: base.cache_dir().join(APP_DIR),
        })
    }

    pub fn config_dir(&self) -> &PathBuf {
        &self.config_dir
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn cache_dir(&self) -> &PathBuf {
        &self.cache_dir
    }
}

/// Config directory (`%APPDATA%\LWEngine`, `~/.config/lwengine`).
pub fn config_dir() -> Result<PathBuf, PathsError> {
    Ok(ProjectPaths::resolve()?.config_dir)
}

/// Default config file path.
pub fn config_file() -> Result<PathBuf, PathsError> {
    Ok(ProjectPaths::resolve()?.config_file())
}

/// Directory for rotated logs.
pub fn log_dir() -> Result<PathBuf, PathsError> {
    Ok(ProjectPaths::resolve()?.log_dir())
}

/// Directory for derived files such as the prepared desktop wallpaper PNG.
pub fn cache_dir() -> Result<PathBuf, PathsError> {
    Ok(ProjectPaths::resolve()?.cache_dir().clone())
}

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error(
        "could not determine the user home directory; \
         set HOME (Linux) or APPDATA/USERPROFILE (Windows)"
    )]
    NoHome,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_file_is_named_config_toml() {
        let path = config_file().expect("home directory must resolve in tests");
        assert!(path.ends_with("config.toml"), "unexpected path: {path:?}");
    }

    #[test]
    fn log_dir_lives_under_data_dir() {
        let paths = ProjectPaths::resolve().expect("home directory must resolve in tests");
        assert!(paths.log_dir().starts_with(paths.data_dir()));
    }

    #[test]
    fn config_and_cache_dirs_differ() {
        let paths = ProjectPaths::resolve().expect("home directory must resolve in tests");
        assert_ne!(paths.config_dir(), paths.cache_dir());
    }
}
