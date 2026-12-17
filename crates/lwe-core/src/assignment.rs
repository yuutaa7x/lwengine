//! Decide which wallpaper applies to a monitor.
//!
//! Pure functions only: the daemon feeds them a validated [`Config`] and the
//! monitor IDs reported by the backend, so the precedence rules are testable
//! without a desktop (INV-2).

use crate::config::{Config, Fit, WallpaperSpec};
use crate::monitor::MonitorId;

/// The wallpaper that should be rendered on one monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub spec: WallpaperSpec,
    pub fit: Fit,
}

/// Resolve the effective assignment for `monitor`.
///
/// Precedence: explicit `[monitor."<id>"]` → `[default]` → nothing assigned.
/// An explicit monitor entry with no wallpaper does **not** fall through to the
/// default: it is an opt-out.
pub fn resolve(config: &Config, monitor: &MonitorId) -> Option<Assignment> {
    let entry = match config.monitors.get(monitor.as_str()) {
        Some(entry) => entry,
        None => config.default.as_ref()?,
    };
    let spec = if let Some(first) = entry.playlist.first() {
        first.clone()
    } else {
        entry.wallpaper.clone()?
    };
    Some(Assignment {
        spec,
        fit: entry.fit.unwrap_or_default(),
    })
}

/// Resolve an assignment given an already-computed map, used by `lwe status`
/// output. Kept separate so tests can build maps without a [`Config`].
pub fn describe(config: &Config, monitors: &[MonitorId]) -> Vec<(MonitorId, Option<Assignment>)> {
    monitors
        .iter()
        .map(|monitor| (monitor.clone(), resolve(config, monitor)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperSource;
    use std::str::FromStr;

    fn spec(value: &str) -> WallpaperSpec {
        WallpaperSpec::from_str(value).expect("valid spec")
    }

    fn config(toml: &str) -> Config {
        toml::from_str::<Config>(toml).expect("valid config")
    }

    #[test]
    fn explicit_monitor_entry_wins() {
        let config = config(
            r#"
[monitor."DP-1:0x01"]
wallpaper = "image:one.png"
fit = "contain"

[default]
wallpaper = "image:fallback.png"
"#,
        );
        let monitor: MonitorId = "DP-1:0x01".parse().unwrap();
        let assignment = resolve(&config, &monitor).expect("must resolve");
        assert_eq!(assignment.spec, spec("image:one.png"));
        assert_eq!(assignment.fit, Fit::Contain);
    }

    #[test]
    fn default_applies_to_unknown_monitor() {
        let config = config("[default]\nwallpaper = \"image:fallback.png\"\n");
        let monitor: MonitorId = "HDMI-2:0x02".parse().unwrap();
        let assignment = resolve(&config, &monitor).expect("must resolve");
        assert_eq!(assignment.spec, spec("image:fallback.png"));
        assert_eq!(assignment.fit, Fit::Cover, "fit defaults to cover");
    }

    #[test]
    fn explicit_entry_without_wallpaper_is_an_opt_out() {
        let config = config(
            r#"
[monitor."DP-1:0x01"]
fit = "stretch"

[default]
wallpaper = "image:fallback.png"
"#,
        );
        let monitor: MonitorId = "DP-1:0x01".parse().unwrap();
        assert_eq!(resolve(&config, &monitor), None);
    }

    #[test]
    fn no_assignment_when_nothing_is_configured() {
        let config = Config::default();
        let monitor: MonitorId = "DP-1:0x01".parse().unwrap();
        assert_eq!(resolve(&config, &monitor), None);
    }

    #[test]
    fn playlist_first_item_takes_precedence_over_wallpaper() {
        let config = config(
            r#"
[default]
wallpaper = "image:fallback.png"
playlist = ["video:one.mp4", "video:two.mp4"]
"#,
        );
        let monitor: MonitorId = "DP-1:0x01".parse().unwrap();
        let assignment = resolve(&config, &monitor).expect("must resolve");
        assert_eq!(assignment.spec, spec("video:one.mp4"));
    }

    #[test]
    fn describe_preserves_monitor_order() {
        let config = config("[default]\nwallpaper = \"shader:plasma\"\n");
        let monitors = vec![
            "DP-1:0x01".parse::<MonitorId>().unwrap(),
            "DP-2:0x02".parse::<MonitorId>().unwrap(),
        ];
        let described = describe(&config, &monitors);
        assert_eq!(described.len(), 2);
        assert_eq!(
            described[1].1.as_ref().map(|a| a.spec.source()),
            Some(WallpaperSource::Shader)
        );
    }
}
