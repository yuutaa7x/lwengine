//! Playback policy: when should the render loop be paused?
//!
//! The decision is a pure function so it can be tested without an OS. The
//! daemon feeds it observed environment state; backends only report facts.

use serde::{Deserialize, Serialize};

/// Why playback is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum PauseReason {
    /// User asked to pause (CLI or tray).
    Manual,
    /// Session locked or the user switched away.
    SessionLocked,
    /// Display is off / DPMS.
    DisplayOff,
    /// A fullscreen application is active.
    Fullscreen,
    /// On battery and charge is below the configured threshold.
    Battery { percent: u8 },
}

impl PauseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::SessionLocked => "session_locked",
            Self::DisplayOff => "display_off",
            Self::Fullscreen => "fullscreen",
            Self::Battery { .. } => "battery",
        }
    }
}

/// Current playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlaybackState {
    Playing,
    Paused { reason: PauseReason },
}

impl PlaybackState {
    pub const fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

/// User-configurable power rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerPolicy {
    pub pause_on_fullscreen: bool,
    /// `0` disables the battery rule.
    pub pause_on_battery_below: u8,
}

impl Default for PowerPolicy {
    fn default() -> Self {
        Self {
            pause_on_fullscreen: true,
            pause_on_battery_below: 20,
        }
    }
}

/// Observed state of the machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EnvironmentState {
    pub session_locked: bool,
    pub display_off: bool,
    pub fullscreen_app: bool,
    /// `None` on desktops / when the platform cannot report it.
    pub battery_percent: Option<u8>,
    pub manual_pause: bool,
}

/// Decide whether rendering should run.
///
/// Precedence: manual > session lock > display off > fullscreen > battery.
pub fn decide(env: &EnvironmentState, policy: &PowerPolicy) -> PlaybackState {
    if env.manual_pause {
        return PlaybackState::Paused {
            reason: PauseReason::Manual,
        };
    }
    if env.session_locked {
        return PlaybackState::Paused {
            reason: PauseReason::SessionLocked,
        };
    }
    if env.display_off {
        return PlaybackState::Paused {
            reason: PauseReason::DisplayOff,
        };
    }
    if env.fullscreen_app && policy.pause_on_fullscreen {
        return PlaybackState::Paused {
            reason: PauseReason::Fullscreen,
        };
    }
    if policy.pause_on_battery_below > 0 {
        if let Some(percent) = env.battery_percent {
            if percent < policy.pause_on_battery_below {
                return PlaybackState::Paused {
                    reason: PauseReason::Battery { percent },
                };
            }
        }
    }
    PlaybackState::Playing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> EnvironmentState {
        EnvironmentState::default()
    }

    #[test]
    fn renders_when_everything_is_normal() {
        assert_eq!(
            decide(&env(), &PowerPolicy::default()),
            PlaybackState::Playing
        );
    }

    #[test]
    fn manual_pause_wins_over_everything() {
        let mut state = env();
        state.manual_pause = true;
        state.session_locked = true;
        state.fullscreen_app = true;
        state.battery_percent = Some(1);
        assert_eq!(
            decide(&state, &PowerPolicy::default()),
            PlaybackState::Paused {
                reason: PauseReason::Manual
            }
        );
    }

    #[test]
    fn session_lock_pause_respects_lock_before_fullscreen() {
        let mut state = env();
        state.session_locked = true;
        state.fullscreen_app = true;
        assert_eq!(
            decide(&state, &PowerPolicy::default()),
            PlaybackState::Paused {
                reason: PauseReason::SessionLocked
            }
        );
    }

    #[test]
    fn fullscreen_can_be_disabled() {
        let mut state = env();
        state.fullscreen_app = true;
        let policy = PowerPolicy {
            pause_on_fullscreen: false,
            ..PowerPolicy::default()
        };
        assert_eq!(decide(&state, &policy), PlaybackState::Playing);
    }

    #[test]
    fn battery_below_threshold_pauses() {
        let mut state = env();
        state.battery_percent = Some(19);
        assert_eq!(
            decide(&state, &PowerPolicy::default()),
            PlaybackState::Paused {
                reason: PauseReason::Battery { percent: 19 }
            }
        );
    }

    #[test]
    fn battery_at_threshold_keeps_playing() {
        let mut state = env();
        state.battery_percent = Some(20);
        assert_eq!(
            decide(&state, &PowerPolicy::default()),
            PlaybackState::Playing
        );
    }

    #[test]
    fn missing_battery_reading_keeps_playing() {
        assert_eq!(
            decide(&env(), &PowerPolicy::default()),
            PlaybackState::Playing
        );
    }

    #[test]
    fn battery_rule_can_be_disabled() {
        let mut state = env();
        state.battery_percent = Some(5);
        let policy = PowerPolicy {
            pause_on_battery_below: 0,
            ..PowerPolicy::default()
        };
        assert_eq!(decide(&state, &policy), PlaybackState::Playing);
    }
}
