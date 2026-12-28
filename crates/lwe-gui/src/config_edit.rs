//! Read and patch the daemon config from the GUI.
//!
//! Only the fields the Power & Media tab edits are touched. The file is
//! patched through `toml_edit` so comments, ordering and fields this version
//! does not know about survive a save (INV-4). The patched text is parsed back
//! through [`lwe_core::config::Config`] and validated before anything is
//! written, and the write goes through a temp file like `Config::save` does.
//!
//! The GUI never calls `Config::save` here: serializing a full `Config` would
//! drop comments and unknown tables.

use std::path::Path;

use lwe_core::config::{Config, HwDecode, UpdateChannel};
use toml_edit::{Document, Item, Table, value};

/// The settings shown on the Power & Media tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub pause_on_fullscreen: bool,
    pub pause_on_battery_below: u8,
    pub crossfade_ms: u32,
    pub max_height: u32,
    pub hw_decode: HwDecode,
    pub updates_enabled: bool,
    pub updates_channel: UpdateChannel,
}

impl Settings {
    /// Copy the editable fields out of a loaded config.
    pub fn from_config(config: &Config) -> Self {
        Self {
            pause_on_fullscreen: config.general.pause_on_fullscreen,
            pause_on_battery_below: config.general.pause_on_battery_below,
            crossfade_ms: config.general.crossfade_ms,
            max_height: config.media.max_height,
            hw_decode: config.media.hw_decode,
            updates_enabled: config.updates.enabled,
            updates_channel: config.updates.channel,
        }
    }
}

/// Read the editable settings from `path`, falling back to defaults when the
/// file does not exist yet (`Config::load_or_default`).
pub fn load(path: &Path) -> Result<Settings, String> {
    let config = Config::load_or_default(path).map_err(|error| error.to_string())?;
    Ok(Settings::from_config(&config))
}

/// Patch `path` with `settings` and write it back.
///
/// The returned string is the new file text; callers send `Reload` afterwards
/// and report the daemon's answer. An invalid combination is rejected before
/// the file is touched.
pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let patched = patch(&text, settings)?;

    // Same validation the daemon runs on Reload, so an invalid value is
    // reported here instead of leaving the daemon on the old config.
    toml::from_str::<Config>(&patched)
        .map_err(|error| format!("the edited settings do not parse: {error}"))?
        .validate()
        .map_err(|error| error.to_string())?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension("toml.tmp");
    std::fs::write(&temp, patched)
        .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|error| format!("cannot replace {}: {error}", path.display()))?;
    }
    std::fs::rename(&temp, path)
        .map_err(|error| format!("cannot move the new config into place: {error}"))?;
    Ok(())
}

/// Return `text` with the editable keys replaced by `settings`.
fn patch(text: &str, settings: &Settings) -> Result<String, String> {
    let mut document: Document = text
        .parse()
        .map_err(|error| format!("cannot parse the config file: {error}"))?;

    let general = section(&mut document, "general")?;
    general["pause_on_fullscreen"] = value(settings.pause_on_fullscreen);
    general["pause_on_battery_below"] = value(i64::from(settings.pause_on_battery_below));
    general["crossfade_ms"] = value(i64::from(settings.crossfade_ms));

    let media = section(&mut document, "media")?;
    media["max_height"] = value(i64::from(settings.max_height));
    media["hw_decode"] = value(settings.hw_decode.as_str());

    let updates = section(&mut document, "updates")?;
    updates["enabled"] = value(settings.updates_enabled);
    updates["channel"] = value(settings.updates_channel.as_str());

    Ok(document.to_string())
}

/// Fetch `name` as a table, creating it when absent or replacing a non-table
/// value (a malformed `general = 1` should not panic the GUI).
fn section<'a>(document: &'a mut Document, name: &str) -> Result<&'a mut Table, String> {
    let root = document.as_table_mut();
    let item = root
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()));
    if !item.is_table() {
        *item = Item::Table(Table::new());
    }
    item.as_table_mut()
        .ok_or_else(|| format!("`{name}` is not a table"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const SAMPLE: &str = r#"# my config
[general]
# keep this comment
pause_on_fullscreen = false
pause_on_battery_below = 30
library = ["C:/Wallpapers"]

[media]
max_height = 1080
hw_decode = "auto"

[future]
unknown = "keep me"
"#;

    fn temp_config(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lwe-gui-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("config.toml")
    }

    #[test]
    fn patch_updates_keys_and_preserves_comments_and_unknown_tables() {
        let settings = Settings {
            pause_on_fullscreen: true,
            pause_on_battery_below: 15,
            crossfade_ms: 250,
            max_height: 720,
            hw_decode: HwDecode::Off,
            updates_enabled: true,
            updates_channel: UpdateChannel::Beta,
        };
        let patched = patch(SAMPLE, &settings).expect("patch must succeed");

        assert!(patched.contains("# my config"));
        assert!(patched.contains("# keep this comment"));
        assert!(patched.contains("[future]"));
        assert!(patched.contains(r#"unknown = "keep me""#));

        let config: Config = toml::from_str(&patched).expect("patched config must parse");
        assert!(config.general.pause_on_fullscreen);
        assert_eq!(config.general.pause_on_battery_below, 15);
        assert_eq!(config.general.crossfade_ms, 250);
        assert_eq!(config.general.library, vec![PathBuf::from("C:/Wallpapers")]);
        assert_eq!(config.media.max_height, 720);
        assert_eq!(config.media.hw_decode, HwDecode::Off);
        assert!(config.updates.enabled);
        assert_eq!(config.updates.channel, UpdateChannel::Beta);
    }

    #[test]
    fn patch_creates_missing_sections() {
        let settings = Settings {
            pause_on_fullscreen: true,
            pause_on_battery_below: 20,
            crossfade_ms: 400,
            max_height: 0,
            hw_decode: HwDecode::Auto,
            updates_enabled: false,
            updates_channel: UpdateChannel::Stable,
        };
        let patched = patch("", &settings).expect("patch must succeed");
        let config: Config = toml::from_str(&patched).expect("patched config must parse");
        assert_eq!(config.general.pause_on_battery_below, 20);
        assert_eq!(config.media.max_height, 0);
    }

    #[test]
    fn save_round_trips_through_disk() {
        let path = temp_config("save");
        std::fs::write(&path, SAMPLE).expect("seed config");
        let settings = Settings {
            pause_on_fullscreen: false,
            pause_on_battery_below: 5,
            crossfade_ms: 400,
            max_height: 1440,
            hw_decode: HwDecode::Auto,
            updates_enabled: false,
            updates_channel: UpdateChannel::Stable,
        };
        save(&path, &settings).expect("save must succeed");

        let loaded = load(&path).expect("load must succeed");
        assert_eq!(loaded, settings);
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(text.contains("# keep this comment"));
        let _ = std::fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn load_uses_defaults_when_the_file_is_missing() {
        let path = temp_config("missing").with_file_name("does-not-exist.toml");
        let settings = load(&path).expect("missing config must fall back to defaults");
        assert_eq!(settings, Settings::from_config(&Config::default()));
    }
}
