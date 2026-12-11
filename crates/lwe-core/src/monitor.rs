//! Monitor identity and display description.
//!
//! Monitor IDs must survive cable reordering and reconnects, so they are never
//! derived from an index. The backend supplies the connector name and EDID
//! bytes; the hash is stable across runs and machines for the same display.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stable identifier such as `DEL41A2:0x0A1B2C3D4E5F6071`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MonitorId(String);

impl MonitorId {
    /// Derive an ID from a connector name (e.g. `DP-1`, `\\.\DISPLAY2`) and the
    /// monitor's EDID blob.
    ///
    /// Uses 64-bit FNV-1a: deterministic, dependency-free, and sufficient for
    /// identity (not for security).
    pub fn from_edid(connector: &str, edid: &[u8]) -> Self {
        let connector = connector.trim().to_ascii_uppercase();
        let mut hash = FNV_OFFSET;
        for byte in connector.as_bytes().iter().chain(edid.iter()) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        Self(format!("{connector}:0x{hash:016X}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MonitorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for MonitorId {
    type Err = MonitorIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(MonitorIdError::Empty);
        }
        Ok(Self(trimmed.to_owned()))
    }
}

/// One physical output as reported by a platform backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub id: MonitorId,
    /// Human-readable name, e.g. `DELL U2720Q`.
    pub name: String,
    pub size_px: (u32, u32),
    /// DPI scale factor (1.0 = no scaling).
    pub scale: f32,
    pub refresh_hz: Option<f32>,
    /// Position in the virtual desktop, in physical pixels.
    pub position: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MonitorIdError {
    #[error("monitor id must not be empty")]
    Empty,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_deterministic() {
        let a = MonitorId::from_edid("DP-1", b"edid-bytes");
        let b = MonitorId::from_edid("DP-1", b"edid-bytes");
        assert_eq!(a, b);
        assert!(a.as_str().starts_with("DP-1:0x"), "unexpected id: {a}");
        assert_eq!(a.as_str().len(), "DP-1:0x".len() + 16);
    }

    #[test]
    fn id_changes_with_edid() {
        let a = MonitorId::from_edid("DP-1", b"one");
        let b = MonitorId::from_edid("DP-1", b"two");
        assert_ne!(a, b);
    }

    #[test]
    fn id_changes_with_connector() {
        let a = MonitorId::from_edid("DP-1", b"edid");
        let b = MonitorId::from_edid("HDMI-A-1", b"edid");
        assert_ne!(a, b);
    }

    #[test]
    fn connector_case_is_normalized() {
        assert_eq!(
            MonitorId::from_edid("dp-1", b"x"),
            MonitorId::from_edid("DP-1", b"x")
        );
    }

    #[test]
    fn empty_id_is_rejected() {
        assert_eq!("  ".parse::<MonitorId>(), Err(MonitorIdError::Empty));
    }

    #[test]
    fn roundtrips_through_display() {
        let id = MonitorId::from_edid("DP-2", b"edid");
        assert_eq!(id.to_string().parse::<MonitorId>().expect("must parse"), id);
    }
}
