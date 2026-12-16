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
pub const PROTOCOL_VERSION: u16 = 4;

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
    /// Read the effective wallpaper assignment (FR-5.1 `lwe get`).
    ///
    /// With `monitor` set, resolves that monitor; otherwise returns every
    /// monitor plus the default assignment.
    GetWallpaper {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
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
    /// Add a folder to the wallpaper library (FR-1.3).
    LibraryAdd {
        path: String,
    },
    /// Remove a folder from the wallpaper library.
    LibraryRemove {
        path: String,
    },
    /// List the configured library folders.
    LibraryList,
    /// Walk every library folder and count supported media files.
    LibraryScan,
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
        /// Decoded video frames dropped by the drop-oldest backlog policy.
        #[serde(default)]
        frame_drops: u64,
        /// Averaged GPU time per presented frame in milliseconds (NFR-3).
        /// Absent on a device without timestamp queries.
        #[serde(default)]
        gpu_frame_ms: Option<f32>,
        /// Slowest presented frame in milliseconds (NFR-3).
        #[serde(default)]
        gpu_frame_max_ms: Option<f32>,
        /// Process start to the first wallpaper on screen, in milliseconds
        /// (NFR-5). Absent until something has been shown.
        #[serde(default)]
        startup_ms: Option<f32>,
        /// GPU adapter name for diagnostics (FR-5.4), when known.
        #[serde(default)]
        adapter: Option<String>,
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
    /// Effective wallpaper assignments (FR-5.1 `lwe get`).
    Assignments {
        entries: Vec<AssignmentEntry>,
    },
    /// Library folders, as stored in `[general] library`.
    Library {
        folders: Vec<LibraryFolder>,
        /// Supported media files across all folders; only `scan` fills this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<usize>,
        /// Folders that could not be read; only `scan` fills this.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        errors: Vec<String>,
    },
}

/// One effective wallpaper assignment reported by `lwe get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignmentEntry {
    /// Monitor ID, or `None` for the `default` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    /// Where the value comes from: `monitor`, `default`, or `none`.
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<WallpaperSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<Fit>,
}

/// One folder in the wallpaper library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFolder {
    /// Absolute path as stored in the config.
    pub path: String,
    /// Whether the folder exists and is readable right now.
    pub exists: bool,
    /// Supported media files found inside; only `scan` fills this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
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

    #[test]
    fn library_command_tags_are_stable() {
        let cases = [
            (Command::LibraryList, "library_list"),
            (Command::LibraryScan, "library_scan"),
            (
                Command::LibraryAdd {
                    path: "C:/Wallpapers".to_owned(),
                },
                "library_add",
            ),
            (
                Command::LibraryRemove {
                    path: "C:/Wallpapers".to_owned(),
                },
                "library_remove",
            ),
        ];
        for (command, tag) in cases {
            let line = encode_line(&Request { id: 2, command }).expect("must encode");
            assert!(line.contains(&format!("\"cmd\":\"{tag}\"")), "{line}");
        }
    }

    #[test]
    fn library_payload_serializes_as_json() {
        let payload = Payload::Library {
            folders: vec![LibraryFolder {
                path: "C:/Wallpapers".to_owned(),
                exists: true,
                files: Some(3),
            }],
            total: Some(3),
            errors: Vec::new(),
        };
        let line = encode_line(&payload).expect("must encode");
        let value: serde_json::Value = serde_json::from_str(&line).expect("must be valid json");
        assert_eq!(value["kind"], "library");
        assert_eq!(value["folders"][0]["path"], "C:/Wallpapers");
        assert_eq!(value["folders"][0]["exists"], true);
        assert_eq!(value["folders"][0]["files"], 3);
        assert_eq!(value["total"], 3);
        assert!(value.get("errors").is_none(), "empty errors are omitted");
    }

    #[test]
    fn library_list_payload_omits_scan_fields() {
        let payload = Payload::Library {
            folders: vec![LibraryFolder {
                path: "C:/Wallpapers".to_owned(),
                exists: false,
                files: None,
            }],
            total: None,
            errors: Vec::new(),
        };
        let line = encode_line(&payload).expect("must encode");
        assert!(!line.contains("\"total\""), "{line}");
        assert!(!line.contains("\"files\""), "{line}");
    }
}
