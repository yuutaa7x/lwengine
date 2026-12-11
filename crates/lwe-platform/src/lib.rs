//! Platform abstraction: monitor enumeration and surface lifecycle.
//!
//! The contract is deliberately small. Backends own native windows/surfaces and
//! report OS facts; policy decisions stay in `lwe-core`.
//!
//! `headless` is always available; `win32` (behind `backend-win32`) attaches to
//! the Explorer desktop; `x11` (M4) and `wayland` (M5) follow.

use std::fmt;
use std::sync::Arc;

pub use lwe_core::monitor::{MonitorId, MonitorInfo};
pub use lwe_core::native::NativeWindow;

#[cfg(all(windows, feature = "backend-win32"))]
pub mod win32;

/// Opaque handle to a render surface owned by a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceHandle(pub u64);

/// What a backend can actually do. Policy degrades when a capability is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackendCapabilities {
    pub multi_monitor: bool,
    pub occlusion_events: bool,
    pub session_events: bool,
    pub fullscreen_detection: bool,
    pub shell_restart_events: bool,
}

/// Events a backend reports to the daemon loop.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayEvent {
    MonitorAdded(MonitorInfo),
    MonitorRemoved(MonitorId),
    MonitorChanged(MonitorInfo),
    /// The desktop shell restarted and surfaces must be re-attached.
    ShellRestarted,
    SessionLocked,
    SessionUnlocked,
    OcclusionChanged {
        surface: SurfaceHandle,
        visible: bool,
    },
}

/// Implemented by every platform backend.
pub trait DisplayBackend: Send + fmt::Debug {
    /// Stable backend name, e.g. `win32`, `x11`, `wayland`, `headless`.
    fn name(&self) -> &'static str;

    fn monitors(&self) -> Result<Vec<MonitorInfo>, PlatformError>;

    fn create_surface(&mut self, monitor: &MonitorId) -> Result<SurfaceHandle, PlatformError>;

    fn destroy_surface(&mut self, surface: SurfaceHandle) -> Result<(), PlatformError>;

    fn resize_surface(
        &mut self,
        surface: SurfaceHandle,
        size: (u32, u32),
    ) -> Result<(), PlatformError>;

    /// Drain pending OS events. Must not block longer than ~16 ms.
    fn poll_events(&mut self) -> Result<Vec<DisplayEvent>, PlatformError>;

    fn capabilities(&self) -> BackendCapabilities;

    /// Borrow the native window behind `surface`, so the renderer can create a
    /// GPU surface. Backends without real windows return `None`.
    fn native_window(&self, surface: SurfaceHandle) -> Option<Arc<dyn NativeWindow>> {
        let _ = surface;
        None
    }
}

/// Select the best backend compiled into this build.
pub fn detect() -> Result<Box<dyn DisplayBackend>, PlatformError> {
    #[cfg(all(windows, feature = "backend-win32"))]
    {
        match win32::Win32Backend::new() {
            Ok(backend) => return Ok(Box::new(backend)),
            Err(error) => {
                tracing::warn!(%error, "win32 backend unavailable; using headless");
            }
        }
    }
    #[cfg(feature = "backend-headless")]
    {
        Ok(Box::new(headless::HeadlessBackend::new()))
    }
    #[cfg(not(feature = "backend-headless"))]
    {
        Err(PlatformError::NoBackend)
    }
}

/// Errors surfaced by platform backends.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("monitor {0} is not connected")]
    UnknownMonitor(MonitorId),
    #[error("unknown surface handle {0:?}")]
    UnknownSurface(SurfaceHandle),
    #[error("no display backend is compiled in; enable `backend-headless` or a platform backend")]
    NoBackend,
    #[error("backend `{backend}` does not support {feature}")]
    Unsupported {
        backend: &'static str,
        feature: &'static str,
    },
    #[error("platform error: {0}")]
    Other(String),
}

pub mod headless {
    //! In-memory backend: no window, no GPU surface. Used by tests, `lwed
    //! --once`, and tools that only need the monitor model.

    use super::{
        BackendCapabilities, DisplayBackend, DisplayEvent, MonitorId, MonitorInfo, PlatformError,
        SurfaceHandle,
    };

    #[derive(Debug)]
    pub struct HeadlessBackend {
        monitors: Vec<MonitorInfo>,
        surfaces: std::collections::HashMap<SurfaceHandle, MonitorId>,
        next_surface: u64,
    }

    impl HeadlessBackend {
        /// Single 1920x1080 virtual display.
        pub fn new() -> Self {
            Self::with_monitors(vec![MonitorInfo {
                id: MonitorId::from_edid("HEADLESS-1", b"lwengine"),
                name: "Headless Display".to_owned(),
                size_px: (1920, 1080),
                scale: 1.0,
                refresh_hz: Some(60.0),
                position: (0, 0),
            }])
        }

        /// Backend with an explicit monitor list.
        pub fn with_monitors(monitors: Vec<MonitorInfo>) -> Self {
            Self {
                monitors,
                surfaces: std::collections::HashMap::new(),
                next_surface: 1,
            }
        }

        pub fn surface_count(&self) -> usize {
            self.surfaces.len()
        }
    }

    impl Default for HeadlessBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl DisplayBackend for HeadlessBackend {
        fn name(&self) -> &'static str {
            "headless"
        }

        fn monitors(&self) -> Result<Vec<MonitorInfo>, PlatformError> {
            Ok(self.monitors.clone())
        }

        fn create_surface(&mut self, monitor: &MonitorId) -> Result<SurfaceHandle, PlatformError> {
            if !self.monitors.iter().any(|known| &known.id == monitor) {
                return Err(PlatformError::UnknownMonitor(monitor.clone()));
            }
            let handle = SurfaceHandle(self.next_surface);
            self.next_surface += 1;
            self.surfaces.insert(handle, monitor.clone());
            Ok(handle)
        }

        fn destroy_surface(&mut self, surface: SurfaceHandle) -> Result<(), PlatformError> {
            self.surfaces
                .remove(&surface)
                .map(|_| ())
                .ok_or(PlatformError::UnknownSurface(surface))
        }

        fn resize_surface(
            &mut self,
            surface: SurfaceHandle,
            size: (u32, u32),
        ) -> Result<(), PlatformError> {
            if !self.surfaces.contains_key(&surface) {
                return Err(PlatformError::UnknownSurface(surface));
            }
            if size.0 == 0 || size.1 == 0 {
                return Err(PlatformError::Other(format!(
                    "refusing to resize surface to {size:?}"
                )));
            }
            Ok(())
        }

        fn poll_events(&mut self) -> Result<Vec<DisplayEvent>, PlatformError> {
            Ok(Vec::new())
        }

        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                multi_monitor: true,
                ..BackendCapabilities::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend() -> headless::HeadlessBackend {
        headless::HeadlessBackend::new()
    }

    #[test]
    fn headless_reports_one_monitor() {
        let backend = backend();
        let monitors = backend.monitors().expect("must list monitors");
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].size_px, (1920, 1080));
        assert_eq!(
            monitors[0].id.as_str().split(':').next(),
            Some("HEADLESS-1")
        );
    }

    #[test]
    fn create_and_destroy_surface() {
        let mut backend = backend();
        let monitor = backend.monitors().expect("must list")[0].id.clone();
        let surface = backend.create_surface(&monitor).expect("must create");
        assert_eq!(backend.surface_count(), 1);
        backend.destroy_surface(surface).expect("must destroy");
        assert_eq!(backend.surface_count(), 0);
    }

    #[test]
    fn unknown_monitor_is_rejected() {
        let mut backend = backend();
        let unknown = MonitorId::from_edid("DP-9", b"nope");
        assert!(matches!(
            backend.create_surface(&unknown),
            Err(PlatformError::UnknownMonitor(_))
        ));
    }

    #[test]
    fn destroying_unknown_surface_fails() {
        let mut backend = backend();
        assert!(matches!(
            backend.destroy_surface(SurfaceHandle(42)),
            Err(PlatformError::UnknownSurface(_))
        ));
    }

    #[test]
    fn zero_sized_resize_is_rejected() {
        let mut backend = backend();
        let monitor = backend.monitors().expect("must list")[0].id.clone();
        let surface = backend.create_surface(&monitor).expect("must create");
        assert!(backend.resize_surface(surface, (0, 1080)).is_err());
        backend
            .resize_surface(surface, (1280, 720))
            .expect("must resize");
    }

    #[test]
    fn headless_has_no_os_events() {
        let mut backend = backend();
        assert!(backend.poll_events().expect("must poll").is_empty());
        assert!(!backend.capabilities().session_events);
    }
}
