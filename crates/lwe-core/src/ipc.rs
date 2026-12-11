//! Local control protocol between `lwe` (client) and `lwed` (daemon).
//!
//! Wire format: one JSON object per line, request/response matched by `id`.
//! The transport is a named pipe on Windows and a Unix domain socket on Linux,
//! restricted to the current user.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{Fit, WallpaperSpec};
use crate::monitor::MonitorInfo;

/// Bumped whenever the request/response shape changes incompatibly.
pub const PROTOCOL_VERSION: u16 = 2;

/// A client request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub command: Command,
}

/// Supported commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Ping,
    Status,
    ListMonitors,
    ConfigPath,
    ConfigShow,
    ConfigValidate,
    /// Assign a wallpaper. `monitor` is a stable monitor ID; `all` targets the
    /// `[default]` section instead. Exactly one of them must be set.
    SetWallpaper {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
        #[serde(default)]
        all: bool,
        spec: WallpaperSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fit: Option<Fit>,
    },
    /// Clear the assignment for one monitor (or the default section).
    ClearWallpaper {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
        #[serde(default)]
        all: bool,
    },
    /// Stop rendering without changing the config.
    Pause,
    /// Resume rendering after [`Command::Pause`].
    Resume,
    /// Re-read the config from disk and apply it.
    Reload,
}

/// A daemon response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Payload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(id: u64, payload: Payload) -> Self {
        Self {
            id,
            ok: true,
            payload: Some(payload),
            error: None,
        }
    }

    pub fn err(id: u64, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            payload: None,
            error: Some(message.into()),
        }
    }
}

/// Typed response bodies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Payload {
    Pong {
        version: String,
        protocol: u16,
        pid: u32,
    },
    Status {
        version: String,
        protocol: u16,
        uptime_secs: u64,
        monitors: usize,
        config_path: String,
        backend: String,
        /// Rendering is paused by the user.
        paused: bool,
        /// Monitors with an assigned wallpaper.
        assignments: usize,
        /// Monitors whose desktop surface is attached and rendering.
        attached: usize,
    },
    Monitors {
        monitors: Vec<MonitorInfo>,
    },
    /// Confirmation for state-changing commands.
    Ack {
        message: String,
    },
    ConfigPath {
        path: String,
    },
    Config {
        toml: String,
    },
    Valid {
        valid: bool,
    },
}

/// Encode a message as a single JSON line.
pub fn encode_line<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(line)
}

/// Decode a single JSON line (trailing newline optional).
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.trim())
}

/// Local IPC transport. Requires the `ipc` feature.
#[cfg(feature = "ipc")]
pub mod transport;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrips() {
        let request = Request {
            id: 7,
            command: Command::ConfigShow,
        };
        let line = encode_line(&request).expect("must encode");
        assert!(line.ends_with('\n'));
        let decoded: Request = decode_line(&line).expect("must decode");
        assert_eq!(decoded, request);
    }

    #[test]
    fn command_tag_is_stable() {
        let line = encode_line(&Request {
            id: 1,
            command: Command::ListMonitors,
        })
        .expect("must encode");
        assert!(line.contains("\"cmd\":\"list_monitors\""), "{line}");
    }

    #[test]
    fn error_response_omits_payload() {
        let line = encode_line(&Response::err(3, "boom")).expect("must encode");
        assert!(!line.contains("payload"), "{line}");
        let decoded: Response = decode_line(&line).expect("must decode");
        assert!(!decoded.ok);
        assert_eq!(decoded.error.as_deref(), Some("boom"));
    }
}
