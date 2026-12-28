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

#[cfg(all(windows, feature = "backend-win32"))]
pub use win32::Win32Backend;

/// Resident working set of this process, in bytes.
///
/// Diagnostic only: the daemon probe reports memory at each step of the attach
/// path with it. NFR-4 uses the private working set instead; see
/// [`ProcessStats::private_working_set_bytes`]. Returns `None` when the OS query
/// fails, never panics.
#[cfg(windows)]
pub fn process_working_set_bytes() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: the handle is the current process (always valid, not owned) and
    // the counter struct lives for the call with its exact size passed in.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .is_ok()
    };
    ok.then_some(counters.WorkingSetSize as u64)
}

/// Resident set size of this process, in bytes (Linux: `/proc/self/statm`).
#[cfg(not(windows))]
pub fn process_working_set_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(resident_pages * 4096)
}

/// CPU time and memory of a process.
///
/// Diagnostic only: `lwe-bench` samples the running daemon with it (NFR-2,
/// NFR-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStats {
    /// Resident working set in bytes (shared plus private pages).
    pub working_set_bytes: u64,
    /// Private working set in bytes: resident pages only this process uses.
    /// This is the memory Task Manager shows and the value NFR-4 limits.
    pub private_working_set_bytes: u64,
    /// Total CPU time (user plus kernel) since the process started.
    pub cpu_time: std::time::Duration,
}

/// Read [`ProcessStats`] for another process (Windows `OpenProcess`).
///
/// Returns `None` when the OS refuses the query (process gone, no permission),
/// never panics.
#[cfg(windows)]
pub fn process_stats(pid: u32) -> Option<ProcessStats> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// `FILETIME` is 100 ns ticks split across two `u32` fields.
    fn ticks(value: FILETIME) -> u64 {
        (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
    }

    if pid == 0 {
        return None;
    }
    // SAFETY: the handle is opened with query-only rights and closed exactly
    // once below; all four `FILETIME` out-parameters and the counter struct are
    // owned locals that outlive their calls, with the struct size passed in.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // `GetProcessMemoryInfo` takes the base struct pointer; the `cb` field
        // says the buffer is the larger EX2 struct, so the API fills both the
        // working set and the private working set.
        let memory_ok = GetProcessMemoryInfo(
            handle,
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
        .is_ok();
        let cpu_ok =
            GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        if !memory_ok {
            return None;
        }
        let cpu_time = if cpu_ok {
            std::time::Duration::from_nanos((ticks(kernel) + ticks(user)).saturating_mul(100))
        } else {
            std::time::Duration::ZERO
        };
        Some(ProcessStats {
            working_set_bytes: counters.WorkingSetSize as u64,
            private_working_set_bytes: counters.PrivateWorkingSetSize as u64,
            cpu_time,
        })
    }
}

/// Read [`ProcessStats`] for another process (Linux `/proc/<pid>`).
///
/// Returns `None` when the process is gone or `/proc` is unreadable.
#[cfg(not(windows))]
pub fn process_stats(pid: u32) -> Option<ProcessStats> {
    /// `USER_HZ`; Linux reports CPU time in these ticks (100 per second).
    const TICKS_PER_SECOND: u64 = 100;

    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;

    // `comm` may contain spaces, so fields are counted after the last `)`.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;

    let working_set_bytes = resident_pages * 4096;
    // `smaps_rollup` splits resident pages into private and shared. Private
    // clean plus private dirty is the closest Linux analogue of the Windows
    // private working set. Fall back to the resident size when unavailable.
    let private_working_set_bytes = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .ok()
        .and_then(|rollup| {
            let mut private_kb = 0u64;
            let mut found = false;
            for line in rollup.lines() {
                let mut parts = line.split_whitespace();
                let Some(key) = parts.next() else { continue };
                if key == "Private_Clean:" || key == "Private_Dirty:" {
                    if let Some(kb) = parts.next().and_then(|v| v.parse::<u64>().ok()) {
                        private_kb += kb;
                        found = true;
                    }
                }
            }
            found.then_some(private_kb * 1024)
        })
        .unwrap_or(working_set_bytes);

    Some(ProcessStats {
        working_set_bytes,
        private_working_set_bytes,
        cpu_time: std::time::Duration::from_millis((utime + stime) * 1000 / TICKS_PER_SECOND),
    })
}

/// A pipe with a large kernel buffer, to hand to a child process as its stdout.
///
/// `Stdio::piped` creates a pipe with the system default buffer (tens of
/// kilobytes), so a 1080p NV12 frame (3 MB) arrives in ~60 `read` calls. Each
/// call costs a syscall and a copy, which is measurable CPU at 30 fps (NFR-2).
/// With a buffer of one megabyte the same frame arrives in a few reads.
///
/// Returns the child's end plus our read end, or `None` when the platform has
/// no way to size a pipe; callers then fall back to `Stdio::piped`.
#[cfg(windows)]
pub fn piped_child_stdout(capacity: u32) -> Option<(std::process::Stdio, std::fs::File)> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
    use windows::Win32::Foundation::{HANDLE, TRUE};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::System::Pipes::CreatePipe;

    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: TRUE,
    };
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: both handles are out-parameters owned by this function, the
    // attributes struct outlives the call, and each handle is converted into an
    // `OwnedHandle` exactly once so it is closed once.
    unsafe {
        if CreatePipe(&mut read, &mut write, Some(&attributes), capacity).is_err() {
            return None;
        }
    }
    // SAFETY: `CreatePipe` succeeded, so both handles are live and owned here.
    let (read, write) = unsafe {
        (
            OwnedHandle::from_raw_handle(read.0 as RawHandle),
            OwnedHandle::from_raw_handle(write.0 as RawHandle),
        )
    };
    Some((std::process::Stdio::from(write), std::fs::File::from(read)))
}

/// Unix pipes are not resizable, and a 64 KB buffer costs far less there, so
/// the decoder keeps `Stdio::piped`.
#[cfg(not(windows))]
pub fn piped_child_stdout(_capacity: u32) -> Option<(std::process::Stdio, std::fs::File)> {
    None
}

/// Opaque handle to a render surface owned by a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceHandle(pub u64);

/// Named shared-texture frame tap published by the backend.
///
/// The producer renders into two BGRA8 shared textures whose names are stable
/// for the life of the tap. The frame mapping header is fixed at 32 bytes:
/// magic `u32`, version `u32`, active `u32`, width `u32`, height `u32`, format
/// `u32`, sequence `u64` (all offsets are little-endian; the sequence is at
/// byte offset 24 and the header is 32 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTap {
    pub width: u32,
    pub height: u32,
    pub slot_names: [String; 2],
}

/// One decoded NV12 video frame for backends with a native video presenter.
pub struct VideoNv12Frame<'a> {
    pub width: u32,
    pub height: u32,
    pub y: &'a [u8],
    pub y_stride: u32,
    pub uv: &'a [u8],
    pub uv_stride: u32,
    pub fit: lwe_core::config::Fit,
}

/// One hardware-decoded video frame that still lives in a GPU texture.
///
/// `texture_ptr` is an opaque native texture pointer (an `ID3D11Texture2D*`
/// on Windows) created on the device returned by
/// [`DisplayBackend::native_video_device`]. The caller keeps the texture
/// alive until the frame is dropped. `array_slice` selects the element of
/// the texture array that holds this frame (0 for a plain texture).
pub struct VideoTextureFrame {
    pub texture_ptr: isize,
    pub array_slice: u32,
    pub width: u32,
    pub height: u32,
    pub fit: lwe_core::config::Fit,
}

/// What a backend can actually do. Policy degrades when a capability is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackendCapabilities {
    pub multi_monitor: bool,
    /// Native NV12 video presentation without a wgpu device (ADR-0009).
    pub native_video_presenter: bool,
    pub occlusion_events: bool,
    pub session_events: bool,
    pub fullscreen_detection: bool,
    pub shell_restart_events: bool,
    /// The backend can hand a still image to the OS desktop wallpaper
    /// (ADR-0007). Without it still images render through the GPU.
    pub desktop_wallpaper: bool,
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

    /// Human-readable GPU adapter name for diagnostics, when known.
    fn adapter_name(&self) -> Option<String> {
        None
    }

    /// Current power/environment facts used by the pause policy (FR-6.2–6.4).
    ///
    /// Backends that cannot observe a fact leave it at its default (`false` /
    /// `None`); the policy then degrades to playing.
    fn environment(&mut self) -> lwe_core::policy::EnvironmentState {
        lwe_core::policy::EnvironmentState::default()
    }

    /// Borrow the native window behind `surface`, so the renderer can create a
    /// GPU surface. Backends without real windows return `None`.
    fn native_window(&self, surface: SurfaceHandle) -> Option<Arc<dyn NativeWindow>> {
        let _ = surface;
        None
    }

    /// Present an NV12 video frame directly to `surface` without a `wgpu`
    /// device (ADR-0009).
    ///
    /// Returns `Ok(false)` when the backend has no native video presenter; the
    /// daemon then falls back to `lwe-render`.
    fn present_video_nv12(
        &mut self,
        surface: SurfaceHandle,
        frame: VideoNv12Frame<'_>,
    ) -> Result<bool, PlatformError> {
        let _ = (surface, frame);
        Ok(false)
    }

    /// Opaque native video device for hardware decode on this backend
    /// (an `ID3D11Device*` on Win32), or `None` when the backend has no
    /// native video presenter. Frames decoded on this device can be shown
    /// with [`Self::present_video_texture`] without touching the CPU.
    fn native_video_device(&mut self) -> Option<isize> {
        None
    }

    /// Present a hardware-decoded GPU texture frame to `surface` (ADR-0009).
    ///
    /// Returns `Ok(false)` when the backend cannot present textures; the
    /// daemon then falls back to its CPU NV12 path.
    fn present_video_texture(
        &mut self,
        surface: SurfaceHandle,
        frame: VideoTextureFrame,
    ) -> Result<bool, PlatformError> {
        let _ = (surface, frame);
        Ok(false)
    }

    /// Fade from the last native video frame on `surface` into the next one
    /// presented there (FR-1.6).
    ///
    /// Called before a new video replaces the current one so the native
    /// presenter can blend the old frame with the incoming frames. Backends
    /// without a native video presenter, and calls with `duration_ms == 0`, are
    /// no-ops (hard cut).
    fn begin_video_crossfade(&mut self, surface: SurfaceHandle, duration_ms: u32) {
        let _ = (surface, duration_ms);
    }

    /// Release any native video presenter / swapchain resources for `surface`
    /// (or all surfaces when `surface` is `None`).
    fn release_video_presenter(&mut self, surface: Option<SurfaceHandle>) {
        let _ = surface;
    }

    /// Show a still image as the desktop wallpaper of the OS.
    ///
    /// Returns `Ok(false)` when the backend has no wallpaper API; the daemon
    /// then falls back to the GPU renderer. Using the OS wallpaper keeps static
    /// wallpapers free of a GPU device and of the 2D paint path, which is not
    /// visible on every shell (see the win32 backend). The image must be an
    /// absolute path to a PNG file.
    fn set_desktop_wallpaper(&mut self, image: &std::path::Path) -> Result<bool, PlatformError> {
        let _ = image;
        Ok(false)
    }

    /// Put back the wallpaper that was active before the first
    /// [`Self::set_desktop_wallpaper`] call. Called when other content takes
    /// over and on shutdown (INV-11).
    fn restore_desktop_wallpaper(&mut self) {}

    fn has_painted_this_session(&self) -> bool {
        false
    }

    fn mark_painted(&mut self) {}

    /// Create (or reuse) the cross-process frame tap for `width` x `height`.
    ///
    /// Returns `Ok(None)` when the backend does not support frame sharing.
    fn create_frame_tap(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<Option<FrameTap>, PlatformError> {
        let _ = (width, height);
        Ok(None)
    }

    /// Sequence number currently published through the frame tap (0 = none).
    fn frame_tap_sequence(&self) -> u64 {
        0
    }

    /// Publish `sequence` after the producer finished writing slot `sequence % 2`.
    fn publish_frame_tap(&mut self, sequence: u64) {
        let _ = sequence;
    }

    /// Hide the current frame from consumers (they fall back until a new frame
    /// is published). Keeps the shared textures and mapping alive.
    fn clear_frame_tap(&mut self) {}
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
