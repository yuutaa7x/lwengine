//! Win32 desktop backend (M1).
//!
//! Wallpapers are ordinary child windows of the desktop's `WorkerW` host, the
//! same trick most wallpaper engines use: the shell keeps our window behind the
//! icon layer, the window never activates, and it is invisible to Alt+Tab and
//! the taskbar (`WS_EX_TOOLWINDOW`).
//!
//! Thread affinity: windows are created on, and must be pumped by, the thread
//! that owns this backend. The daemon owns the backend on its render thread and
//! never moves it after a window exists (see [`Win32Backend`]'s `Send` impl).
//!
//! `WorkerW` is recreated by Explorer on resolution changes, shell restarts, and
//! when the user toggles desktop icons. [`Win32Backend::poll_events`] therefore
//! checks the parent chain periodically and reports [`DisplayEvent::ShellRestarted`]
//! so the daemon can rebuild surfaces instead of leaking dead ones.

mod frame_tap;
pub mod gui;
mod video;

use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::fmt;
use std::num::NonZeroIsize;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lwe_core::native::NativeWindow;
use lwe_core::policy::EnvironmentState;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HBRUSH, HDC,
    HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    GetSystemPowerStatus, HPOWERNOTIFY, RegisterPowerSettingNotification, SYSTEM_POWER_STATUS,
    UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW,
    WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    EnumWindows, FindWindowExW, FindWindowW, GA_ROOT, GWL_STYLE, GetAncestor, GetClassNameW,
    GetClientRect, GetForegroundWindow, GetParent, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsZoomed, MSG, PBT_POWERSETTINGCHANGE, PM_REMOVE,
    PeekMessageW, RegisterClassW, SMTO_NORMAL, SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER,
    SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageTimeoutW, SetParent,
    SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage, WM_DISPLAYCHANGE,
    WM_POWERBROADCAST, WNDCLASS_STYLES, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use super::{
    BackendCapabilities, DisplayBackend, DisplayEvent, FrameTap, MonitorId, MonitorInfo,
    PlatformError, SurfaceHandle,
};

/// Broadcast message that asks Explorer to re-parent `SHELLDLL_DefView` and
/// spawn the `WorkerW` that sits behind desktop icons. Undocumented, but stable
/// since Windows 8 and used by every wallpaper engine.
const SPAWN_WORKERW_MESSAGE: u32 = 0x052C;

/// Our window class. Registered once per process.
const WALLPAPER_CLASS: &str = "LWEngineWallpaper";

/// How often the parent chain is verified. Explorer restarts are rare; 500 ms
/// still re-attaches well inside the 2 s M1 budget.
const SHELL_PROBE_INTERVAL: Duration = Duration::from_millis(500);

/// Set by the window procedure when Windows reports a display change.
static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);

/// Set by the window procedure from `WM_POWERBROADCAST` (display on/off).
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);

/// `GUID_CONSOLE_DISPLAY_STATE`: 0 = off, 1 = on, 2 = dimmed.
const GUID_CONSOLE_DISPLAY_STATE: windows::core::GUID =
    windows::core::GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

/// A wallpaper window parented to the desktop shell.
pub struct Win32Window {
    hwnd: HWND,
    monitor: MonitorId,
}

impl fmt::Debug for Win32Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Win32Window")
            .field("hwnd", &format_args!("{:?}", self.hwnd))
            .field("monitor", &self.monitor)
            .finish()
    }
}

// SAFETY: `HWND` is a raw pointer wrapper, so the automatic impls are absent.
// The handle is owned by `Win32Backend` and only used from the thread that
// created it. The renderer receives the handle through `raw-window-handle`,
// which copies the value, and the daemon keeps backend and renderer on the same
// render thread.
unsafe impl Send for Win32Window {}
// SAFETY: see the `Send` impl; no interior mutation happens through shared refs.
unsafe impl Sync for Win32Window {}

impl Win32Window {
    /// Raw window handle, for tests and diagnostics inside this crate.
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl HasWindowHandle for Win32Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.hwnd.0 as isize).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd);
        // wgpu's Vulkan backend refuses a Win32 surface without the module
        // instance ("Vulkan requires raw-window-handle's Win32::hinstance to be
        // set"); DX12 ignores it. Leaving it unset made a Vulkan build unable to
        // create any surface.
        // SAFETY: `GetModuleHandleW(None)` only reads the module handle of the
        // current executable and does not dereference user pointers.
        if let Ok(module) = unsafe { GetModuleHandleW(None) } {
            handle.hinstance = NonZeroIsize::new(module.0 as isize);
        }
        // SAFETY: the window is owned by the backend for at least as long as
        // this borrow; destroying it requires `&mut Win32Backend`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

impl HasDisplayHandle for Win32Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: the Win32 display handle borrows no data.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }
}

impl NativeWindow for Win32Window {
    fn size(&self) -> (u32, u32) {
        let mut rect = RECT::default();
        // SAFETY: `self.hwnd` is a live window owned by the backend.
        if unsafe { GetClientRect(self.hwnd, &mut rect) }.is_ok()
            && rect.right > 0
            && rect.bottom > 0
        {
            return (rect.right as u32, rect.bottom as u32);
        }
        (1, 1)
    }

    fn monitor(&self) -> &MonitorId {
        &self.monitor
    }

    fn is_alive(&self) -> bool {
        // SAFETY: `IsWindow` only reads the handle table; a destroyed window
        // returns FALSE instead of dereferencing anything.
        unsafe { IsWindow(Some(self.hwnd)).as_bool() }
    }
}

/// Win32 desktop backend.
#[derive(Debug)]
pub struct Win32Backend {
    monitors: Vec<MonitorInfo>,
    rects: HashMap<MonitorId, RECT>,
    surfaces: HashMap<SurfaceHandle, Arc<Win32Window>>,
    next_surface: u64,
    class_registered: bool,
    last_shell_probe: Instant,
    shell_probe_paused_until: Option<Instant>,
    /// Wallpaper that was active before this run painted a still image.
    previous_wallpaper: Option<PathBuf>,
    /// True after this session handed a new wallpaper to the OS.
    has_painted_this_session: bool,
    /// Power-setting notification for the display state (one per backend).
    display_notify: Option<HPOWERNOTIFY>,
    video_presenter: video::Win32VideoPresenter,
    /// Cross-process BGRA frame tap, created on demand by the daemon.
    frame_tap: Option<frame_tap::Win32FrameTap>,
    last_fullscreen_app: Option<bool>,
    last_foreground: Option<isize>,
}

// SAFETY: the backend owns thread-affine `HWND`s. The daemon constructs it on
// the render thread and never moves it afterwards; the impl exists because
// `DisplayBackend` is `Send` so it can be boxed. Moving a populated backend to
// another thread would be a bug, not an allowed pattern.
unsafe impl Send for Win32Backend {}

impl Win32Backend {
    /// Enable per-monitor DPI awareness and enumerate the current monitors.
    pub fn new() -> Result<Self, PlatformError> {
        enable_dpi_awareness();
        let (monitors, rects) = enumerate_monitors()?;
        Ok(Self {
            monitors,
            rects,
            surfaces: HashMap::new(),
            next_surface: 1,
            class_registered: false,
            last_shell_probe: Instant::now(),
            shell_probe_paused_until: None,
            // Capture the wallpaper in use right now, on every start. A path
            // cached by an earlier run is never reused: the user may have
            // changed the desktop wallpaper while the daemon was not running.
            previous_wallpaper: current_wallpaper().filter(|path| !path.as_os_str().is_empty()),
            has_painted_this_session: false,
            display_notify: None,
            video_presenter: video::Win32VideoPresenter::new(),
            frame_tap: None,
            last_fullscreen_app: None,
            last_foreground: None,
        })
    }

    fn register_class(&mut self) -> Result<(), PlatformError> {
        if self.class_registered {
            return Ok(());
        }
        let class = wide(WALLPAPER_CLASS);
        let instance = module_handle();
        let wndclass = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR::from_raw(class.as_ptr()),
        };
        // SAFETY: `wndclass` points to a live, correctly laid out struct.
        let atom = unsafe { RegisterClassW(&wndclass) };
        if atom == 0 {
            let error = windows::core::Error::from_win32();
            // Another backend in this process already registered the class.
            const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;
            if error.code().0 & 0xFFFF != ERROR_CLASS_ALREADY_EXISTS {
                return Err(PlatformError::Other(format!(
                    "registering the wallpaper window class: {error}"
                )));
            }
        }
        self.class_registered = true;
        Ok(())
    }

    /// Re-enumerate monitors and diff against the cached list.
    fn refresh_monitors(&mut self) -> Result<Vec<DisplayEvent>, PlatformError> {
        let (monitors, rects) = enumerate_monitors()?;
        let previous: HashMap<MonitorId, MonitorInfo> = self
            .monitors
            .iter()
            .cloned()
            .map(|monitor| (monitor.id.clone(), monitor))
            .collect();
        let mut events = Vec::new();
        let mut seen = Vec::with_capacity(monitors.len());

        for monitor in &monitors {
            seen.push(monitor.id.clone());
            match previous.get(&monitor.id) {
                None => events.push(DisplayEvent::MonitorAdded(monitor.clone())),
                Some(old) if old != monitor => {
                    events.push(DisplayEvent::MonitorChanged(monitor.clone()));
                    if let Some(rect) = rects.get(&monitor.id) {
                        self.reposition(monitor, *rect);
                    }
                }
                Some(_) => {}
            }
        }
        for old in &self.monitors {
            if !seen.contains(&old.id) {
                events.push(DisplayEvent::MonitorRemoved(old.id.clone()));
            }
        }

        self.monitors = monitors;
        self.rects = rects;
        Ok(events)
    }

    /// Move an existing window to cover `monitor`.
    fn reposition(&mut self, monitor: &MonitorInfo, rect: RECT) {
        let Some(window) = self.surfaces.get(&surface_for(&self.surfaces, &monitor.id)) else {
            return;
        };
        let parent = unsafe { GetParent(window.hwnd) }.unwrap_or_default();
        place_window(window.hwnd, parent, rect);
    }

    /// True when any wallpaper window lost its `WorkerW` parent.
    fn shell_lost(&self) -> bool {
        if self.surfaces.is_empty() {
            return false;
        }
        self.surfaces
            .values()
            .any(|window| match parent_class(window.hwnd) {
                Some(class) => !is_shell_host(&class),
                None => true,
            })
    }
}

impl Drop for Win32Backend {
    fn drop(&mut self) {
        // INV-11: never leave the user with a wallpaper we switched in.
        self.restore_desktop_wallpaper();
        self.clear_frame_tap();
    }
}

impl DisplayBackend for Win32Backend {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, PlatformError> {
        Ok(self.monitors.clone())
    }

    fn create_surface(&mut self, monitor: &MonitorId) -> Result<SurfaceHandle, PlatformError> {
        let info = self
            .monitors
            .iter()
            .find(|known| &known.id == monitor)
            .cloned()
            .ok_or_else(|| PlatformError::UnknownMonitor(monitor.clone()))?;
        let rect = *self
            .rects
            .get(monitor)
            .ok_or_else(|| PlatformError::UnknownMonitor(monitor.clone()))?;

        self.register_class()?;
        let parent = find_shell_host().ok_or_else(|| {
            PlatformError::Other(
                "desktop shell not ready: neither WorkerW nor Progman was found".to_owned(),
            )
        })?;

        let class = wide(WALLPAPER_CLASS);
        let title = wide(&format!("LWEngine - {}", info.name));
        let style = WS_CHILD | WS_VISIBLE;
        let ex_style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

        // SAFETY: class/title buffers live for the call; the parent window is
        // owned by Explorer.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR::from_raw(class.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                style,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(parent),
                None,
                Some(module_handle()),
                None,
            )
        }
        .map_err(|error| PlatformError::Other(format!("creating a wallpaper window: {error}")))?;

        // SAFETY: `hwnd` is the window just created above.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetParent(hwnd, Some(parent));
        }
        // Subscribe to display on/off notifications once for this backend
        // (FR-6.3). The window procedure stores the state in `DISPLAY_OFF`.
        if self.display_notify.is_none() {
            // SAFETY: `hwnd` is a live window owned by this backend; the GUID
            // outlives the call and Windows copies it.
            match unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(hwnd.0),
                    &GUID_CONSOLE_DISPLAY_STATE,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            } {
                Ok(handle) => {
                    self.display_notify = Some(handle);
                    DISPLAY_OFF.store(false, Ordering::Relaxed);
                }
                Err(error) => {
                    tracing::warn!(%error, "display power notifications unavailable");
                }
            }
        }
        place_window(hwnd, parent, rect);

        let handle = SurfaceHandle(self.next_surface);
        self.next_surface += 1;
        self.surfaces.insert(
            handle,
            Arc::new(Win32Window {
                hwnd,
                monitor: monitor.clone(),
            }),
        );
        self.shell_probe_paused_until = None;
        tracing::debug!(monitor = %monitor, ?hwnd, "attached wallpaper window to the desktop shell");
        Ok(handle)
    }

    fn destroy_surface(&mut self, surface: SurfaceHandle) -> Result<(), PlatformError> {
        self.video_presenter.release(Some(surface.0));
        let window = self
            .surfaces
            .remove(&surface)
            .ok_or(PlatformError::UnknownSurface(surface))?;
        // SAFETY: the window is owned by this backend and was created on this
        // thread. Dropping the `Arc` before that would leave a dangling handle.
        unsafe {
            let _ = DestroyWindow(window.hwnd);
        }
        if self.surfaces.is_empty() {
            if let Some(notify) = self.display_notify.take() {
                // SAFETY: the handle came from `RegisterPowerSettingNotification`
                // and is unregistered exactly once.
                unsafe {
                    let _ = UnregisterPowerSettingNotification(notify);
                }
            }
        }
        tracing::debug!(?surface, "destroyed wallpaper window");
        Ok(())
    }

    fn resize_surface(
        &mut self,
        surface: SurfaceHandle,
        size: (u32, u32),
    ) -> Result<(), PlatformError> {
        let window = self
            .surfaces
            .get(&surface)
            .ok_or(PlatformError::UnknownSurface(surface))?;
        if size.0 == 0 || size.1 == 0 {
            return Err(PlatformError::Other(format!(
                "refusing to resize a surface to {size:?}"
            )));
        }
        // SAFETY: `hwnd` is live; only size and z-order change.
        let result = unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                0,
                0,
                size.0 as i32,
                size.1 as i32,
                SWP_NOACTIVATE | SWP_NOMOVE,
            )
        };
        if result.is_ok() {
            self.video_presenter.resize(surface.0, size);
        }
        result
            .map_err(|error| PlatformError::Other(format!("resizing a wallpaper window: {error}")))
    }

    fn poll_events(&mut self) -> Result<Vec<DisplayEvent>, PlatformError> {
        pump_messages();

        let mut events = Vec::new();
        if DISPLAY_CHANGED.swap(false, Ordering::Relaxed) {
            events.extend(self.refresh_monitors()?);
        }

        let paused = self
            .shell_probe_paused_until
            .is_some_and(|until| Instant::now() < until);
        if !paused && self.last_shell_probe.elapsed() >= SHELL_PROBE_INTERVAL {
            self.last_shell_probe = Instant::now();
            if self.shell_lost() {
                tracing::warn!("desktop shell restarted; surfaces must be re-created");
                self.shell_probe_paused_until = Some(Instant::now() + Duration::from_secs(2));
                events.push(DisplayEvent::ShellRestarted);
            }
        }

        Ok(events)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            multi_monitor: true,
            native_video_presenter: true,
            shell_restart_events: true,
            session_events: true,
            fullscreen_detection: true,
            desktop_wallpaper: true,
            ..BackendCapabilities::default()
        }
    }

    fn adapter_name(&self) -> Option<String> {
        // SAFETY: DXGI factory creation takes no pointers; the returned COM
        // interface is owned locally and dropped at the end.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        // SAFETY: the factory and adapter are live COM interfaces owned here.
        let desc = unsafe {
            let adapter = factory.EnumAdapters1(0).ok()?;
            adapter.GetDesc1().ok()?
        };
        let end = desc
            .Description
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        (!name.trim().is_empty()).then_some(name)
    }

    fn environment(&mut self) -> EnvironmentState {
        // SAFETY: the shell query takes no pointers and returns a state.
        let query_state = unsafe { SHQueryUserNotificationState() }.ok();
        let query_fullscreen = matches!(
            query_state,
            Some(state) if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_BUSY
        );
        let foreground = foreground_window();
        let class = foreground.as_ref().map_or("", |(_, class)| class.as_str());
        let fg_hwnd = foreground.as_ref().map_or(0, |(hwnd, _)| hwnd.0 as isize);
        let shell_host = foreground
            .as_ref()
            .is_some_and(|(hwnd, class)| foreground_is_shell_host(*hwnd, class));
        let covers_monitor = foreground
            .as_ref()
            .is_some_and(|(hwnd, _)| foreground_covers_monitor(*hwnd));
        // Pause whenever any non-shell window is focused (windowed, maximized,
        // or fullscreen); keep playing only while the desktop/shell is active.
        let _ = covers_monitor;
        let fullscreen_app =
            (foreground.is_some() && !shell_host) || (query_fullscreen && !shell_host);
        if self.last_fullscreen_app != Some(fullscreen_app) || self.last_foreground != Some(fg_hwnd)
        {
            self.last_fullscreen_app = Some(fullscreen_app);
            self.last_foreground = Some(fg_hwnd);
            let fg_pid = foreground.as_ref().map_or(0, |(hwnd, _)| window_pid(*hwnd));
            let fg_process = process_name(fg_pid);
            let root_class = foreground
                .as_ref()
                .map_or(String::new(), |(hwnd, _)| window_class(root_window(*hwnd)));
            tracing::info!(
                fullscreen = fullscreen_app,
                query = ?query_state,
                query_fullscreen,
                class,
                root_class,
                hwnd = fg_hwnd,
                pid = fg_pid,
                process = fg_process,
                shell_host,
                covers_monitor,
                "fullscreen detection changed"
            );
        }
        let session_locked = session_is_locked();

        let battery_percent = {
            let mut status = SYSTEM_POWER_STATUS::default();
            // SAFETY: `status` is a live out-parameter owned by this frame.
            match unsafe { GetSystemPowerStatus(&mut status) } {
                Ok(()) if status.ACLineStatus == 0 && status.BatteryLifePercent != 255 => {
                    Some(status.BatteryLifePercent)
                }
                _ => None,
            }
        };

        EnvironmentState {
            session_locked,
            display_off: DISPLAY_OFF.load(Ordering::Relaxed),
            fullscreen_app,
            battery_percent,
            manual_pause: false,
        }
    }

    fn native_window(&self, surface: SurfaceHandle) -> Option<Arc<dyn NativeWindow>> {
        self.surfaces
            .get(&surface)
            .map(|window| Arc::clone(window) as Arc<dyn NativeWindow>)
    }

    /// Hand a still image to Explorer as the desktop wallpaper.
    ///
    /// Windows 11 24H2 paints the desktop wallpaper in the composition layer,
    /// above the GDI content of the child windows we own, so a painted window
    /// stays invisible there. Letting Explorer paint the still image keeps the
    /// daemon free of a GPU device and its driver memory.
    fn set_desktop_wallpaper(&mut self, image: &Path) -> Result<bool, PlatformError> {
        // Normally captured at startup; fall back to the current wallpaper if
        // the shell reported none then.
        if self.previous_wallpaper.is_none() {
            self.previous_wallpaper =
                current_wallpaper().filter(|path| !path.as_os_str().is_empty());
        }
        set_wallpaper(image)?;
        self.has_painted_this_session = true;
        Ok(true)
    }

    fn restore_desktop_wallpaper(&mut self) {
        if !self.has_painted_this_session {
            // This run never changed the desktop wallpaper; repainting it would
            // only cost a full desktop refresh (NFR-5).
            return;
        }
        let Some(previous) = self.previous_wallpaper.take() else {
            return;
        };
        if let Err(error) = set_wallpaper(&previous) {
            tracing::warn!(path = %previous.display(), %error, "could not restore the desktop wallpaper");
        }
    }

    fn has_painted_this_session(&self) -> bool {
        self.has_painted_this_session
    }

    fn mark_painted(&mut self) {
        self.has_painted_this_session = true;
    }

    fn present_video_nv12(
        &mut self,
        surface: SurfaceHandle,
        frame: crate::VideoNv12Frame<'_>,
    ) -> Result<bool, PlatformError> {
        let window = self
            .surfaces
            .get(&surface)
            .ok_or(PlatformError::UnknownSurface(surface))?;
        let hwnd = window.hwnd;
        let monitor = window.monitor.clone();
        let rect = self.rects.get(&monitor).copied().unwrap_or_default();
        let output_size = (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        );
        self.video_presenter.present(
            surface.0,
            hwnd,
            output_size,
            frame,
            self.frame_tap.as_mut(),
        )?;
        Ok(true)
    }

    fn native_video_device(&mut self) -> Option<isize> {
        self.video_presenter.device_ptr()
    }

    fn present_video_texture(
        &mut self,
        surface: SurfaceHandle,
        frame: crate::VideoTextureFrame,
    ) -> Result<bool, PlatformError> {
        let window = self
            .surfaces
            .get(&surface)
            .ok_or(PlatformError::UnknownSurface(surface))?;
        let hwnd = window.hwnd;
        let monitor = window.monitor.clone();
        let rect = self.rects.get(&monitor).copied().unwrap_or_default();
        let output_size = (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        );
        self.video_presenter.present_texture(
            surface.0,
            hwnd,
            output_size,
            frame,
            self.frame_tap.as_mut(),
        )?;
        Ok(true)
    }

    fn begin_video_crossfade(&mut self, surface: SurfaceHandle, duration_ms: u32) {
        self.video_presenter.begin_fade(surface.0, duration_ms);
    }

    fn release_video_presenter(&mut self, surface: Option<SurfaceHandle>) {
        self.video_presenter.release(surface.map(|s| s.0));
    }

    fn create_frame_tap(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<Option<FrameTap>, PlatformError> {
        if let Some(existing) = self.frame_tap.as_ref()
            && existing.width() == width
            && existing.height() == height
        {
            tracing::debug!(width, height, "shared frame tap reused");
            return Ok(Some(FrameTap {
                width,
                height,
                slot_names: [
                    frame_tap::SLOT_NAMES[0].to_owned(),
                    frame_tap::SLOT_NAMES[1].to_owned(),
                ],
            }));
        }
        self.clear_frame_tap();
        self.frame_tap = None;
        match frame_tap::Win32FrameTap::new(width, height) {
            Ok(tap) => {
                self.frame_tap = Some(tap);
                tracing::info!(width, height, "shared frame tap ready");
                Ok(Some(FrameTap {
                    width,
                    height,
                    slot_names: [
                        frame_tap::SLOT_NAMES[0].to_owned(),
                        frame_tap::SLOT_NAMES[1].to_owned(),
                    ],
                }))
            }
            Err(error) => {
                tracing::warn!(%error, "could not create the shared frame tap");
                Ok(None)
            }
        }
    }

    fn frame_tap_sequence(&self) -> u64 {
        self.frame_tap.as_ref().map_or(0, |tap| tap.seq())
    }

    fn publish_frame_tap(&mut self, sequence: u64) {
        if let Some(tap) = self.frame_tap.as_mut() {
            tap.publish(sequence);
        }
    }

    fn clear_frame_tap(&mut self) {
        if let Some(tap) = self.frame_tap.as_mut() {
            tap.clear();
        }
    }
}

/// Longest wallpaper path Windows reports, including the terminating NUL.
const MAX_WALLPAPER_PATH: usize = 260;

/// Class name of a live window, empty when it cannot be read.
fn window_class(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer has 64 UTF-16 units and the API writes at most that
    // many, returning the copied length.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        String::new()
    }
}

/// Foreground window handle and class name.
fn foreground_window() -> Option<(HWND, String)> {
    // SAFETY: `GetForegroundWindow` returns a borrowed handle or null.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    Some((hwnd, window_class(hwnd)))
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out-pointer; the call only reads the window.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// Base file name of the process at `pid`, empty when it cannot be read.
fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: `OpenProcess` returns an owned handle or an error.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buffer = [0u16; 320];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer is valid for `len` UTF-16 units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: the handle came from `OpenProcess` and is closed once here.
    unsafe {
        let _ = CloseHandle(process);
    }
    if !ok {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path.as_str())
        .to_owned()
}

/// True when the process at `pid` is WacOS, Sequoia Shell, or lwed.
fn process_is_wacos(pid: u32) -> bool {
    let name = process_name(pid).to_ascii_lowercase();
    name.starts_with("wacos") || name.starts_with("sequoia") || name.starts_with("lwed")
}

/// Top-level ancestor of a window, or the window itself when it is top-level.
fn root_window(hwnd: HWND) -> HWND {
    // SAFETY: the call only reads the window tree.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.0.is_null() { hwnd } else { root }
}

/// True when the window is part of the desktop shell, WacOS, or is a DWM
/// transition window (`Ghost`, shown while a window is minimized/maximized).
///
/// WacOS keeps fullscreen shell windows (`SequoiaMesa`, its apps and panels).
/// Windows reports `QUNS_BUSY` / `QUNS_RUNNING_D3D_FULL_SCREEN` while they are
/// on the desktop, even when no application is in exclusive fullscreen. Treat
/// those windows as shell hosts so LWEngine does not pause on the desktop.
fn foreground_is_shell_host(hwnd: HWND, class: &str) -> bool {
    let root = root_window(hwnd);
    let root_class = if root == hwnd {
        class.to_owned()
    } else {
        window_class(root)
    };
    let is_shell_class = |c: &str| {
        c.starts_with("Sequoia")
            || c.starts_with("WacOS")
            || matches!(
                c,
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "SHELLDLL_DefView"
                    | "SysListView32"
                    | "DirectUIHWND"
                    | "Ghost"
                    | "LWEngineWallpaper"
            )
    };
    if is_shell_class(class) || is_shell_class(&root_class) {
        return true;
    }
    for h in [hwnd, root] {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out-pointer; the call only reads the window.
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
        if process_is_wacos(pid) {
            return true;
        }
    }
    false
}

/// True when the foreground window covers its monitor and is not a normal
/// maximized window with a title bar. Uses the top-level ancestor so child
/// windows of a host never look like fullscreen apps on their own.
fn foreground_covers_monitor(hwnd: HWND) -> bool {
    let root = root_window(hwnd);
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer; the call only reads the window.
    if unsafe { GetWindowRect(root, &mut rect) }.is_err() {
        return false;
    }
    // SAFETY: the call takes a live window handle.
    let monitor = unsafe { MonitorFromWindow(root, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid out-pointer and `monitor` is live.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return false;
    }
    let monitor_rect = info.rcMonitor;
    let covers = rect.left <= monitor_rect.left + 1
        && rect.top <= monitor_rect.top + 1
        && rect.right >= monitor_rect.right - 1
        && rect.bottom >= monitor_rect.bottom - 1;
    if !covers {
        return false;
    }
    // A normal maximized window with a title bar is not fullscreen.
    // SAFETY: the calls only read the window style/state.
    let maximized = unsafe { IsZoomed(root) }.as_bool();
    // SAFETY: the call reads the window style.
    let style = unsafe { GetWindowLongW(root, GWL_STYLE) } as u32;
    !(maximized && style & WS_CAPTION.0 != 0)
}

/// Wallpaper currently shown by the shell, if it reports one.
fn current_wallpaper() -> Option<PathBuf> {
    let mut buffer = vec![0u16; MAX_WALLPAPER_PATH];
    // SAFETY: the buffer is `MAX_WALLPAPER_PATH` UTF-16 units and the call is
    // told its length, so Windows never writes past the end.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            MAX_WALLPAPER_PATH as u32,
            Some(buffer.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_err() {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0)?;
    if end == 0 {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buffer[..end])))
}

/// Ask the shell to paint `path` on the desktop.
fn set_wallpaper(path: &Path) -> Result<(), PlatformError> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: the buffer is NUL terminated and outlives the call; Windows only
    // reads it.
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr() as *mut c_void),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .map_err(|error| {
        PlatformError::Other(format!(
            "setting the desktop wallpaper to {}: {error}",
            path.display()
        ))
    })
}

/// Find the surface handle that belongs to `monitor`, if any.
fn surface_for(
    surfaces: &HashMap<SurfaceHandle, Arc<Win32Window>>,
    monitor: &MonitorId,
) -> SurfaceHandle {
    surfaces
        .iter()
        .find(|(_, window)| &window.monitor == monitor)
        .map(|(handle, _)| *handle)
        .unwrap_or(SurfaceHandle(0))
}

fn module_handle() -> windows::Win32::Foundation::HINSTANCE {
    // SAFETY: `GetModuleHandleW(None)` returns this process's module handle and
    // requires no buffers.
    unsafe { GetModuleHandleW(None) }
        .map(|module| windows::Win32::Foundation::HINSTANCE(module.0))
        .unwrap_or_default()
}

/// Per-monitor V2 awareness so `EnumDisplayMonitors` reports physical pixels.
///
/// `lwed.exe` embeds the awareness in its application manifest (FR-3.3, see
/// `crates/lwe-daemon/lwed.exe.manifest`). This runtime call stays as a
/// fallback for binaries without the manifest (e.g. tests or renamed copies);
/// Windows returns access denied when the manifest already set it, which is
/// ignored below.
fn enable_dpi_awareness() {
    // SAFETY: the call takes no pointers and is idempotent enough for our use.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => tracing::debug!("per-monitor V2 DPI awareness enabled"),
        // ERROR_ACCESS_DENIED means the awareness was already set by a manifest
        // or by a host process; that is fine.
        Err(error) => tracing::debug!(%error, "DPI awareness not changed (already set?)"),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_to_string(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_DISPLAYCHANGE => {
            DISPLAY_CHANGED.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_POWERBROADCAST if wparam.0 as u32 == PBT_POWERSETTINGCHANGE => {
            // SAFETY: lparam points at a POWERBROADCAST_SETTING followed by a
            // 4-byte DWORD payload; we validate the GUID and length before
            // reading the state byte.
            unsafe {
                let setting =
                    lparam.0 as *const windows::Win32::System::Power::POWERBROADCAST_SETTING;
                if !setting.is_null()
                    && (*setting).PowerSetting == GUID_CONSOLE_DISPLAY_STATE
                    && (*setting).DataLength >= 4
                {
                    let state = (*setting).Data.as_ptr().read();
                    DISPLAY_OFF.store(state == 0, Ordering::Relaxed);
                }
            }
            LRESULT(1)
        }

        // SAFETY: forwarding an unhandled message with the original arguments.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// True when the current WTS session reports the locked state (FR-6.3).
fn session_is_locked() -> bool {
    let mut buffer = windows::core::PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: out pointers are valid for the duration of the call; when it
    // succeeds, `buffer` is a WTS-allocated block freed below.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    if ok.is_err() || buffer.is_null() || (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
        return false;
    }
    // SAFETY: the buffer holds a WTSINFOEXW (the API wrote at least its size).
    let locked = unsafe {
        let info = &*(buffer.0 as *const WTSINFOEXW);
        info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
    };
    // SAFETY: `buffer` was allocated by WTSQuerySessionInformationW.
    unsafe {
        WTSFreeMemory(buffer.0 as *mut c_void);
    }
    locked
}

fn pump_messages() {
    let mut message = MSG::default();
    // SAFETY: standard message pump on the thread that owns the windows.
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        // SAFETY: `message` came from `PeekMessageW`.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Find the desktop window that hosts the icon layer, `SHELLDLL_DefView`.
///
/// Sending [`SPAWN_WORKERW_MESSAGE`] to `Progman` asks Explorer for the classic
/// layout, where `SHELLDLL_DefView` moves into its own top-level `WorkerW` and
/// that `WorkerW` becomes our parent.
///
/// Windows 11 24H2 ignores that request and keeps `SHELLDLL_DefView` as a child
/// of `Progman`, with the wallpaper painter `WorkerW` as its sibling below it.
/// Parenting to a top-level `WorkerW` there is wrong: those windows sit at the
/// bottom of the desktop z-order, under `Progman`, so the wallpaper is drawn
/// where nothing can see it. The parent must be the window that owns the icon
/// layer, so the search returns whichever window that is.
fn find_shell_host() -> Option<HWND> {
    let progman_class = wide("Progman");
    let progman = unsafe { FindWindowW(PCWSTR::from_raw(progman_class.as_ptr()), PCWSTR::null()) }
        .ok()
        .filter(|window| !window.is_invalid());

    if let Some(progman) = progman {
        // SAFETY: documented (but undocumented by Microsoft) shell message.
        unsafe {
            SendMessageTimeoutW(
                progman,
                SPAWN_WORKERW_MESSAGE,
                WPARAM(0xD),
                LPARAM(0),
                SMTO_NORMAL,
                1000,
                None,
            );
            SendMessageTimeoutW(
                progman,
                SPAWN_WORKERW_MESSAGE,
                WPARAM(0xD),
                LPARAM(1),
                SMTO_NORMAL,
                1000,
                None,
            );
        }
    }

    // Locate the top-level window that hosts `SHELLDLL_DefView`.
    let mut shell_host: Option<HWND> = None;
    let mut context = ShellSearch {
        result: &mut shell_host,
    };
    // SAFETY: the callback only reads the window tree and writes through a
    // pointer that outlives the `EnumWindows` call.
    let _ = unsafe {
        EnumWindows(
            Some(find_shell_host_proc),
            LPARAM(&mut context as *mut ShellSearch<'_> as isize),
        )
    };

    // Classic layout: `SHELLDLL_DefView` lives in a dedicated `WorkerW`.
    // Windows 11 24H2: it stays in `Progman`, which is then the parent.
    shell_host.or(progman)
}

struct ShellSearch<'a> {
    result: &'a mut Option<HWND>,
}

unsafe extern "system" fn find_shell_host_proc(window: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` was set by `find_shell_host` to a live `ShellSearch`.
    let context = unsafe { &mut *(lparam.0 as *mut ShellSearch<'_>) };
    let class = wide("SHELLDLL_DefView");
    // SAFETY: probing a live top-level window for a child of known class.
    let found = unsafe {
        FindWindowExW(
            Some(window),
            None,
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::null(),
        )
    };
    if let Ok(child) = found {
        if !child.is_invalid() {
            *context.result = Some(window);
            return BOOL(0); // stop enumeration
        }
    }
    BOOL(1) // keep going
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` points at the `Vec<RawMonitor>` owned by `enumerate_monitors`.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<RawMonitor>) };
    if let Some(raw) = raw_monitor(monitor) {
        out.push(raw);
    }
    BOOL(1)
}

struct RawMonitor {
    info: MonitorInfo,
    rect: RECT,
}

fn raw_monitor(monitor: HMONITOR) -> Option<RawMonitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `MONITORINFOEXW` starts with a `MONITORINFO`, and `cbSize` tells
    // Windows which layout to fill.
    let ok = unsafe {
        GetMonitorInfoW(
            monitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    };
    if !ok.as_bool() {
        return None;
    }

    let device_name = wide_to_string(&info.szDevice);
    let rect = info.monitorInfo.rcMonitor;
    let width = (rect.right - rect.left).max(1) as u32;
    let height = (rect.bottom - rect.top).max(1) as u32;

    // `GetDpiForMonitor` needs Shcore, which is present on every supported OS.
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    // SAFETY: out pointers are valid for the duration of the call.
    let dpi = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = if dpi.is_ok() && dpi_x > 0 {
        dpi_x as f32 / 96.0
    } else {
        1.0
    };

    // The monitor device string is the friendly name; `DeviceID` is the
    // hardware path that stays stable across reboots and cable swaps.
    let mut device = DISPLAY_DEVICEW {
        cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    let name_buffer = wide(&device_name);
    // SAFETY: `device` is a properly sized struct and the name buffer is live.
    let enumerated =
        unsafe { EnumDisplayDevicesW(PCWSTR::from_raw(name_buffer.as_ptr()), 0, &mut device, 0) };
    let (name, edid) = if enumerated.as_bool() {
        (
            wide_to_string(&device.DeviceString),
            wide_to_string(&device.DeviceID),
        )
    } else {
        (device_name.clone(), String::new())
    };

    let friendly = if name.trim().is_empty() {
        device_name.clone()
    } else {
        name
    };

    Some(RawMonitor {
        info: MonitorInfo {
            id: MonitorId::from_edid(&device_name, edid.as_bytes()),
            name: friendly,
            size_px: (width, height),
            scale,
            // Refresh rate is reported through `EnumDisplaySettingsW`, which is
            // not wired up yet; `None` means "unknown", not 60 Hz.
            refresh_hz: None,
            position: (rect.left, rect.top),
        },
        rect,
    })
}

fn enumerate_monitors() -> Result<(Vec<MonitorInfo>, HashMap<MonitorId, RECT>), PlatformError> {
    let mut raw: Vec<RawMonitor> = Vec::new();
    // SAFETY: `EnumDisplayMonitors` calls the callback synchronously; `raw`
    // outlives the call.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM(&mut raw as *mut Vec<RawMonitor> as isize),
        )
    };
    if !ok.as_bool() && raw.is_empty() {
        return Err(PlatformError::Other(format!(
            "enumerating displays: {}",
            windows::core::Error::from_win32()
        )));
    }

    let mut monitors = Vec::with_capacity(raw.len());
    let mut rects = HashMap::with_capacity(raw.len());
    for entry in raw {
        rects.insert(entry.info.id.clone(), entry.rect);
        monitors.push(entry.info);
    }
    // Primary monitor first, then left-to-right, so the order is stable.
    monitors.sort_by_key(|monitor| (monitor.position.1, monitor.position.0));
    Ok((monitors, rects))
}

/// Move and size a wallpaper window inside `parent`.
fn place_window(hwnd: HWND, parent: HWND, rect: RECT) {
    let mut parent_rect = RECT::default();
    // SAFETY: `parent` is a live shell window; failure leaves `parent_rect` zeroed.
    let _ = unsafe { GetWindowRect(parent, &mut parent_rect) };
    let x = rect.left - parent_rect.left;
    let y = rect.top - parent_rect.top;
    let width = (rect.right - rect.left).max(1);
    let height = (rect.bottom - rect.top).max(1);

    // Sit directly below the icon layer, not at the bottom of the z-order.
    //
    // Windows 11 keeps `SHELLDLL_DefView` under `Progman` and paints the user's
    // wallpaper in a full-size `WorkerW` child of `Progman`. Moving to
    // `HWND_BOTTOM` puts us *under* that WorkerW, which is opaque, so the
    // desktop keeps showing the old wallpaper. Inserting right after
    // `SHELLDLL_DefView` keeps us above the wallpaper painter and below the
    // icons.
    let class = wide("SHELLDLL_DefView");
    // SAFETY: `parent` is a live shell window; a missing child yields an error.
    let anchor = unsafe {
        FindWindowExW(
            Some(parent),
            None,
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::null(),
        )
    };
    let insert_after = match anchor {
        Ok(view) if !view.is_invalid() => Some(view),
        _ => Some(HWND(std::ptr::dangling_mut::<c_void>())), // HWND_BOTTOM
    };
    // SAFETY: `hwnd` is a live wallpaper window; `insert_after` is either the
    // icon view or the documented `HWND_BOTTOM` sentinel.
    let result = unsafe {
        SetWindowPos(
            hwnd,
            insert_after,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    if let Err(error) = result {
        tracing::warn!(%error, "failed to position a wallpaper window");
    }
}

fn parent_class(hwnd: HWND) -> Option<String> {
    // SAFETY: `hwnd` is only used to read its parent; a dead handle returns 0.
    let parent = unsafe { GetParent(hwnd) }.ok()?;
    if parent.is_invalid() {
        return None;
    }
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer is 64 UTF-16 units, the documented maximum class name.
    let len = unsafe { GetClassNameW(parent, &mut buffer) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

fn is_shell_host(class: &str) -> bool {
    class.eq_ignore_ascii_case("WorkerW") || class.eq_ignore_ascii_case("Progman")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_strings_are_nul_terminated() {
        let buffer = wide("WorkerW");
        assert_eq!(buffer.last(), Some(&0));
        assert_eq!(wide_to_string(&buffer), "WorkerW");
    }

    #[test]
    fn wide_to_string_stops_at_the_first_nul() {
        let buffer = [b'A' as u16, b'B' as u16, 0, b'C' as u16];
        assert_eq!(wide_to_string(&buffer), "AB");
    }

    #[test]
    fn shell_hosts_are_recognized_case_insensitively() {
        assert!(is_shell_host("WorkerW"));
        assert!(is_shell_host("workerw"));
        assert!(is_shell_host("Progman"));
        assert!(!is_shell_host("Shell_TrayWnd"));
    }
}
