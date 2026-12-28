//! Configuration model and TOML loading.
//!
//! Rules (see `AGENTS.md`, INV-4):
//! - Unknown *fields* are tolerated so that newer configs do not break older
//!   builds.
//! - Unknown *values* fail with an error naming the offending config path.
//! - `Config::default()` is always valid.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::de::Visitor;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Smallest accepted `[media] max_height`; below this content is unusable.
pub const MIN_MEDIA_HEIGHT: u32 = 240;
/// Largest accepted `[media] max_height`, matching 8K displays.
pub const MAX_MEDIA_HEIGHT: u32 = 8192;
/// Largest accepted `[general] crossfade_ms` (FR-1.6).
pub const MAX_CROSSFADE_MS: u32 = 10_000;

/// How a wallpaper is scaled to a monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Fill the screen, cropping overflow (default).
    #[default]
    Cover,
    /// Fit entirely on screen, letterboxing if needed.
    Contain,
    /// Ignore aspect ratio.
    Stretch,
    /// Native size, centered.
    Center,
}

impl Fit {
    /// Stable lowercase name used in config and CLI output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
            Self::Center => "center",
        }
    }
}

impl fmt::Display for Fit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kind of content a wallpaper spec refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperSource {
    Image,
    Video,
    Shader,
    /// Content package `.lwe` (zip with `manifest.toml` + assets, FR-2.5).
    Package,
}

impl WallpaperSource {
    /// Prefix used in config and on the CLI, e.g. `video:aurora.mp4`.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Shader => "shader",
            Self::Package => "package",
        }
    }
}

/// A wallpaper reference such as `image:fallback.jpg` or `shader:plasma.wgsl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperSpec {
    source: WallpaperSource,
    locator: String,
}

impl WallpaperSpec {
    /// Build a spec, rejecting an empty locator.
    pub fn new(source: WallpaperSource, locator: impl Into<String>) -> Result<Self, ConfigError> {
        let locator = locator.into();
        let trimmed = locator.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::InvalidWallpaperSpec {
                value: format!("{}:", source.prefix()),
                reason: "locator must not be empty".to_owned(),
            });
        }
        Ok(Self {
            source,
            locator: trimmed.to_owned(),
        })
    }

    pub const fn source(&self) -> WallpaperSource {
        self.source
    }

    pub fn locator(&self) -> &str {
        &self.locator
    }
}

impl FromStr for WallpaperSpec {
    type Err = ConfigError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (prefix, locator) =
            value
                .split_once(':')
                .ok_or_else(|| ConfigError::InvalidWallpaperSpec {
                    value: value.to_owned(),
                    reason: "expected `source:locator` (e.g. `video:aurora.mp4`)".to_owned(),
                })?;
        let source = match prefix.trim() {
            "image" => WallpaperSource::Image,
            "video" => WallpaperSource::Video,
            "shader" => WallpaperSource::Shader,
            "package" => WallpaperSource::Package,
            other => {
                return Err(ConfigError::InvalidWallpaperSpec {
                    value: value.to_owned(),
                    reason: format!(
                        "unknown source `{other}`; expected `image`, `video`, `shader`, or `package`"
                    ),
                });
            }
        };
        Self::new(source, locator)
    }
}

impl fmt::Display for WallpaperSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.source.prefix(), self.locator)
    }
}

impl Serialize for WallpaperSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for WallpaperSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SpecVisitor;

        impl Visitor<'_> for SpecVisitor {
            type Value = WallpaperSpec;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a wallpaper spec like `video:aurora.mp4`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                WallpaperSpec::from_str(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(SpecVisitor)
    }
}

/// Global settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Pause rendering while an application is fullscreen.
    pub pause_on_fullscreen: bool,
    /// Pause rendering when on battery and charge percent is below this value.
    /// `0` disables the rule.
    pub pause_on_battery_below: u8,
    /// Folders scanned for wallpapers.
    pub library: Vec<PathBuf>,
    /// Crossfade duration between wallpapers, in milliseconds (FR-1.6).
    ///
    /// `0` disables crossfade (hard cut). Defaults to 400 ms.
    pub crossfade_ms: u32,
    /// Enable the cross-process frame tap (ADR-0012, e.g. for WacOS).
    ///
    /// Disabled by default so normal users do not pay for an extra D3D11 device
    /// and per-frame GPU copy.
    pub frame_tap: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            pause_on_fullscreen: true,
            pause_on_battery_below: 20,
            library: Vec::new(),
            crossfade_ms: 400,
            frame_tap: false,
        }
    }
}

/// Whether video decoding may use the GPU's decoder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HwDecode {
    /// Use hardware decoding when the file and GPU support it (default).
    #[default]
    Auto,
    /// Always decode on the CPU.
    Off,
}

impl HwDecode {
    /// Stable lowercase name used in config and CLI output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for HwDecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Media decoding settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Media {
    /// Upper bound for decoded content height, in pixels (FR-2.9).
    ///
    /// `0` means "as tall as the monitor": a 4K video on a 1080p screen is
    /// decoded at 1080p instead of full size. Set a smaller value to save more
    /// resources, or a larger one to keep detail on high-DPI screens.
    pub max_height: u32,
    /// Hardware decode policy. `auto` tries the GPU decoder first and falls
    /// back to software when the file or driver does not support it.
    pub hw_decode: HwDecode,
}

/// Order in which playlist items are played (FR-1.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaylistOrder {
    /// Play items in the order listed (default).
    #[default]
    Sequential,
    /// Pick a random different item after each interval.
    Shuffle,
}

/// Per-monitor overrides. Every field is optional so `[default]` can be sparse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    pub wallpaper: Option<WallpaperSpec>,
    pub fit: Option<Fit>,
    /// Playlist cycled on this monitor (FR-1.5). When non-empty it takes
    /// precedence over `wallpaper`.
    pub playlist: Vec<WallpaperSpec>,
    /// Seconds each playlist item stays active (FR-1.5). Defaults to 60.
    pub playlist_interval_secs: u64,
    /// Sequential or shuffle order for the playlist (FR-1.5).
    pub playlist_order: PlaylistOrder,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            wallpaper: None,
            fit: None,
            playlist: Vec::new(),
            playlist_interval_secs: 60,
            playlist_order: PlaylistOrder::Sequential,
        }
    }
}

/// Update release channel (opt-in only, see ADR-0013).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

impl UpdateChannel {
    /// Lowercase config value for this channel.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// Optional update-checking preferences (disabled by default, NFR-9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Updates {
    /// Allow explicit update checks when `true`. Never pings in the background
    /// while `false` (the default).
    pub enabled: bool,
    /// Release channel to follow when updates are enabled.
    pub channel: UpdateChannel,
}

/// Root configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub media: Media,
    pub updates: Updates,
    /// Keyed by stable monitor ID (see [`crate::monitor::MonitorId`]).
    #[serde(rename = "monitor")]
    pub monitors: BTreeMap<String, MonitorConfig>,
    /// Fallback assignment for monitors without an explicit entry.
    pub default: Option<MonitorConfig>,
}

fn validate_playlist(entry: &MonitorConfig, prefix: &str) -> Result<(), ConfigError> {
    if !entry.playlist.is_empty() && entry.playlist_interval_secs == 0 {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.playlist_interval_secs"),
            reason: "playlist interval must be at least 1 second".to_owned(),
        });
    }
    for (index, spec) in entry.playlist.iter().enumerate() {
        spec.validate_for(&format!("{prefix}.playlist[{index}]"))?;
    }
    Ok(())
}

impl Config {
    /// Load and validate a config file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = toml::from_str(&text)?;
        config.validate()?;
        Ok(config)
    }

    /// Load a config file, falling back to defaults when it does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        match Self::load(path) {
            Err(ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(Self::default())
            }
            other => other,
        }
    }

    /// Check value ranges and structural invariants.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.media.max_height != 0
            && !(MIN_MEDIA_HEIGHT..=MAX_MEDIA_HEIGHT).contains(&self.media.max_height)
        {
            return Err(ConfigError::Invalid {
                field: "media.max_height".to_owned(),
                reason: format!(
                    "must be 0 (follow the monitor) or between {MIN_MEDIA_HEIGHT} and {MAX_MEDIA_HEIGHT}, got {}",
                    self.media.max_height
                ),
            });
        }
        if self.general.pause_on_battery_below > 100 {
            return Err(ConfigError::Invalid {
                field: "general.pause_on_battery_below".to_owned(),
                reason: format!(
                    "must be between 0 and 100, got {}",
                    self.general.pause_on_battery_below
                ),
            });
        }
        if self.general.crossfade_ms > MAX_CROSSFADE_MS {
            return Err(ConfigError::Invalid {
                field: "general.crossfade_ms".to_owned(),
                reason: format!(
                    "must be between 0 and {MAX_CROSSFADE_MS}, got {}",
                    self.general.crossfade_ms
                ),
            });
        }
        for (index, path) in self.general.library.iter().enumerate() {
            if path.as_os_str().is_empty() {
                return Err(ConfigError::Invalid {
                    field: format!("general.library[{index}]"),
                    reason: "library path must not be empty".to_owned(),
                });
            }
        }
        for (id, monitor) in &self.monitors {
            if id.trim().is_empty() {
                return Err(ConfigError::Invalid {
                    field: "monitor".to_owned(),
                    reason: "monitor IDs must not be empty".to_owned(),
                });
            }
            if let Some(spec) = &monitor.wallpaper {
                spec.validate_for(&format!("monitor.\"{id}\".wallpaper"))?;
            }
            validate_playlist(monitor, &format!("monitor.\"{id}\""))?;
        }
        if let Some(default) = &self.default {
            if let Some(spec) = &default.wallpaper {
                spec.validate_for("default.wallpaper")?;
            }
            validate_playlist(default, "default")?;
        }
        Ok(())
    }

    /// Render the config back to TOML (used by `lwe config show`).
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Persist the config, creating the parent directory.
    ///
    /// The write goes to a sibling temp file first so a crash cannot leave a
    /// truncated `config.toml` behind. Renaming over an existing file is not
    /// atomic on Windows, so the destination is removed first; the window is
    /// tiny and the temp file still contains the full document.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let text = self.to_toml()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, text).map_err(|source| ConfigError::Write {
            path: temp.clone(),
            source,
        })?;
        if path.exists() {
            std::fs::remove_file(path).map_err(|source| ConfigError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        }
        std::fs::rename(&temp, path).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Assign a wallpaper to one monitor, replacing any previous assignment.
    pub fn set_monitor_wallpaper(
        &mut self,
        monitor: &crate::monitor::MonitorId,
        spec: WallpaperSpec,
        fit: Option<Fit>,
    ) {
        let entry = self
            .monitors
            .entry(monitor.as_str().to_owned())
            .or_default();
        entry.wallpaper = Some(spec);
        entry.playlist.clear();
        if let Some(fit) = fit {
            entry.fit = Some(fit);
        }
    }

    /// Assign a wallpaper to every monitor without an explicit entry.
    pub fn set_default_wallpaper(&mut self, spec: WallpaperSpec, fit: Option<Fit>) {
        let entry = self.default.get_or_insert_with(MonitorConfig::default);
        entry.wallpaper = Some(spec);
        entry.playlist.clear();
        if let Some(fit) = fit {
            entry.fit = Some(fit);
        }
    }
}

impl WallpaperSpec {
    fn validate_for(&self, field: &str) -> Result<(), ConfigError> {
        if self.locator.trim().is_empty() {
            return Err(ConfigError::Invalid {
                field: field.to_owned(),
                reason: "wallpaper locator must not be empty".to_owned(),
            });
        }
        Ok(())
    }
}

/// Errors produced while loading or validating configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config at {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("failed to write config at {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config value at `{field}`: {reason}")]
    Invalid { field: String, reason: String },
    #[error("invalid wallpaper spec `{value}`: {reason}")]
    InvalidWallpaperSpec { value: String, reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[general]
pause_on_fullscreen = false
pause_on_battery_below = 15
library = ["C:/Wallpapers"]

[monitor."DEL41A2:0x0A1B"]
wallpaper = "video:aurora.mp4"
fit = "cover"

[default]
wallpaper = "image:fallback.jpg"
"#;

    #[test]
    fn parses_sample_config() {
        let config: Config = toml::from_str(SAMPLE).expect("sample must parse");
        config.validate().expect("sample must be valid");

        assert_eq!(config.monitors.len(), 1);
        let monitor = &config.monitors["DEL41A2:0x0A1B"];
        assert_eq!(monitor.fit, Some(Fit::Cover));
        assert_eq!(
            monitor.wallpaper.as_ref().map(WallpaperSpec::source),
            Some(WallpaperSource::Video)
        );
        assert_eq!(
            config
                .default
                .as_ref()
                .and_then(|d| d.wallpaper.as_ref())
                .map(ToString::to_string),
            Some("image:fallback.jpg".to_owned())
        );
    }

    #[test]
    fn defaults_are_valid() {
        Config::default()
            .validate()
            .expect("default config must be valid");
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: Config = toml::from_str("[general]\n").expect("must parse");
        assert!(config.general.pause_on_fullscreen);
        assert_eq!(config.general.pause_on_battery_below, 20);
    }

    #[test]
    fn unknown_fields_are_tolerated() {
        let config: Config = toml::from_str(
            r#"
[general]
pause_on_battery_below = 20
future_option = true

[monitor."X:0x1"]
wallpaper = "image:a.png"
unknown = "ignored"
"#,
        )
        .expect("unknown fields must not break parsing");
        assert_eq!(config.monitors.len(), 1);
    }

    #[test]
    fn unknown_wallpaper_source_is_rejected() {
        let error = toml::from_str::<Config>(
            r#"
[default]
wallpaper = "hologram:x.bin"
"#,
        )
        .expect_err("unknown source must fail");
        let message = error.to_string();
        assert!(
            message.contains("unknown source `hologram`"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn removed_fps_cap_field_still_loads() {
        // The old config schema had `general.fps_cap`; existing files must keep
        // loading after it was removed.
        let config: Config = toml::from_str("[general]\nfps_cap = 60\n").expect("must parse");
        config
            .validate()
            .expect("a removed field must not break validation");
    }

    #[test]
    fn media_max_height_defaults_to_following_the_monitor() {
        let config = Config::default();
        assert_eq!(config.media.max_height, 0);
        assert_eq!(config.media.hw_decode, HwDecode::Auto);
    }

    #[test]
    fn hw_decode_roundtrips_and_rejects_unknown_values() {
        let config: Config = toml::from_str("[media]\nhw_decode = \"off\"\n").expect("must parse");
        assert_eq!(config.media.hw_decode, HwDecode::Off);
        let rendered = config.to_toml().expect("must serialize");
        assert!(rendered.contains("hw_decode = \"off\""), "{rendered}");
        assert!(toml::from_str::<Config>("[media]\nhw_decode = \"cuda\"\n").is_err());
    }

    #[test]
    fn media_max_height_accepts_zero_and_in_range() {
        for value in [0, MIN_MEDIA_HEIGHT, 720, 2160, MAX_MEDIA_HEIGHT] {
            let config: Config =
                toml::from_str(&format!("[media]\nmax_height = {value}\n")).expect("must parse");
            config
                .validate()
                .unwrap_or_else(|error| panic!("{value} must be accepted: {error}"));
        }
    }

    #[test]
    fn media_max_height_rejects_tiny_values() {
        let config: Config = toml::from_str("[media]\nmax_height = 100\n").expect("must parse");
        let error = config.validate().expect_err("100 must be rejected");
        assert!(error.to_string().contains("media.max_height"));
    }

    #[test]
    fn media_max_height_rejects_absurd_values() {
        let config: Config = toml::from_str("[media]\nmax_height = 99999\n").expect("must parse");
        let error = config.validate().expect_err("99999 must be rejected");
        assert!(error.to_string().contains("media.max_height"));
    }

    #[test]
    fn battery_threshold_above_100_is_invalid() {
        let config: Config =
            toml::from_str("[general]\npause_on_battery_below = 150\n").expect("must parse");
        let error = config.validate().expect_err("150 must be rejected");
        assert!(error.to_string().contains("pause_on_battery_below"));
    }

    #[test]
    fn wallpaper_spec_roundtrips() {
        let spec = WallpaperSpec::from_str("shader:plasma.wgsl").expect("valid spec");
        assert_eq!(spec.to_string(), "shader:plasma.wgsl");
        let package = WallpaperSpec::from_str("package:aurora.lwe").expect("valid package spec");
        assert_eq!(package.source(), WallpaperSource::Package);
        assert_eq!(package.to_string(), "package:aurora.lwe");
        assert_eq!(spec.source(), WallpaperSource::Shader);
        assert_eq!(spec.locator(), "plasma.wgsl");
    }

    #[test]
    fn wallpaper_spec_requires_locator() {
        assert!(WallpaperSpec::from_str("video:").is_err());
        assert!(WallpaperSpec::from_str("image:   ").is_err());
    }

    #[test]
    fn wallpaper_spec_requires_prefix() {
        assert!(WallpaperSpec::from_str("aurora.mp4").is_err());
    }

    #[test]
    fn serialization_is_stable() {
        let config: Config = toml::from_str(SAMPLE).expect("must parse");
        let rendered = config.to_toml().expect("must serialize");
        let reparsed: Config = toml::from_str(&rendered).expect("must roundtrip");
        assert_eq!(config, reparsed);
    }

    #[test]
    fn assign_and_reload_monitor_wallpaper() {
        let mut config = Config::default();
        let monitor: crate::monitor::MonitorId = "DP-1:0xAB".parse().expect("valid id");
        config.set_monitor_wallpaper(
            &monitor,
            WallpaperSpec::from_str("image:test.png").expect("valid spec"),
            Some(Fit::Contain),
        );
        let rendered = config.to_toml().expect("must serialize");
        let reparsed: Config = toml::from_str(&rendered).expect("must roundtrip");
        let entry = &reparsed.monitors["DP-1:0xAB"];
        assert_eq!(
            entry.wallpaper.as_ref().map(ToString::to_string),
            Some("image:test.png".to_owned())
        );
        assert_eq!(entry.fit, Some(Fit::Contain));
    }

    #[test]
    fn playlist_parses_with_defaults() {
        let config: Config = toml::from_str(
            r#"
[default]
playlist = ["image:one.png", "video:two.mp4"]
playlist_order = "shuffle"
"#,
        )
        .expect("must parse");
        let entry = config.default.as_ref().expect("default entry");
        assert_eq!(entry.playlist.len(), 2);
        assert_eq!(entry.playlist_interval_secs, 60);
        assert_eq!(entry.playlist_order, PlaylistOrder::Shuffle);
    }

    #[test]
    fn playlist_interval_zero_is_rejected() {
        let config: Config = toml::from_str(
            r#"
[default]
playlist = ["image:one.png"]
playlist_interval_secs = 0
"#,
        )
        .expect("must parse");
        let error = config.validate().expect_err("0 must be rejected");
        assert!(error.to_string().contains("playlist_interval_secs"));
    }

    #[test]
    fn setting_a_wallpaper_clears_the_playlist() {
        let mut config = Config::default();
        let monitor: crate::monitor::MonitorId = "DP-1:0xAB".parse().expect("valid id");
        config.monitors.insert(
            "DP-1:0xAB".to_owned(),
            MonitorConfig {
                playlist: vec![WallpaperSpec::from_str("image:one.png").unwrap()],
                ..MonitorConfig::default()
            },
        );
        config.set_monitor_wallpaper(
            &monitor,
            WallpaperSpec::from_str("image:two.png").unwrap(),
            None,
        );
        assert!(config.monitors["DP-1:0xAB"].playlist.is_empty());
        assert_eq!(
            config.monitors["DP-1:0xAB"]
                .wallpaper
                .as_ref()
                .map(ToString::to_string),
            Some("image:two.png".to_owned())
        );
    }

    #[test]
    fn crossfade_defaults_to_400_ms_and_accepts_zero() {
        assert_eq!(Config::default().general.crossfade_ms, 400);
        let old: Config =
            toml::from_str("[general]\npause_on_fullscreen = true\n").expect("old config");
        assert_eq!(old.general.crossfade_ms, 400);
        let off: Config = toml::from_str("[general]\ncrossfade_ms = 0\n").expect("zero");
        off.validate().expect("zero disables crossfade");
        assert_eq!(off.general.crossfade_ms, 0);
    }

    #[test]
    fn crossfade_over_the_maximum_is_rejected() {
        let mut config = Config::default();
        config.general.crossfade_ms = MAX_CROSSFADE_MS + 1;
        let error = config.validate().expect_err("too long must fail");
        assert!(error.to_string().contains("general.crossfade_ms"));
    }

    #[test]
    fn save_is_atomic_and_reloadable() {
        let dir = std::env::temp_dir().join(format!(
            "lwe-config-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let path = dir.join("config.toml");
        let mut config = Config::default();
        config.general.pause_on_battery_below = 30;

        config.save(&path).expect("first save must succeed");
        config.general.pause_on_battery_below = 45;
        config.save(&path).expect("second save must succeed");

        let loaded = Config::load(&path).expect("must reload");
        assert_eq!(loaded.general.pause_on_battery_below, 45);
        assert!(
            !path.with_extension("toml.tmp").exists(),
            "temp left behind"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
