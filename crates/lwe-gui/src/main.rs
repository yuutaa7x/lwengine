//! `lwe-gui` — native settings window and tray icon for LWEngine.
//!
//! The GUI is a client of the daemon, exactly like `lwe`: every action goes
//! through the IPC commands in `lwe_core::ipc`. It has no renderer and never
//! touches wallpaper state itself, except for editing `config.toml` on the
//! Power & Media tab (followed by `Reload`, so the daemon still validates and
//! applies the change; see `config_edit`).
//!
//! Layout: a Fluent-style settings window with a left navigation rail
//! (Library, Settings, Status), a right side panel that slides in when a
//! wallpaper is selected, plus a tray icon that can pause/resume, open the
//! config, show the window, and exit. Closing the window hides it to the tray;
//! only Exit quits.
//!
//! FR-5.5 (tray icon), FR-5.6 (GUI settings), FR-5.7 (drag-and-drop and
//! preview thumbnails).

#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

mod config_edit;
mod ipc;
mod library;
mod theme;
mod update;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::{App, NativeOptions};
use egui::{
    Align, Align2, CentralPanel, Color32, Context, CornerRadius, FontId, Layout, RichText,
    ScrollArea, Stroke, StrokeKind, TextureHandle, TextureOptions, TopBottomPanel, Ui, Vec2,
};
use lwe_core::config::{Fit, HwDecode, UpdateChannel, WallpaperSource, WallpaperSpec};
use lwe_core::ipc::{AssignmentEntry, Command as IpcCommand, LibraryFolder, Payload};
use lwe_core::monitor::MonitorInfo;
use theme::{CARD_RADIUS, NavIcon, Palette, SidebarIcon};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use ipc::{CallKind, IpcClient};
use library::{MediaItem, MediaKind, ScanEvent, ScanHandle};

/// How often the status is polled while the window is visible.
const STATUS_REFRESH: Duration = Duration::from_secs(1);
/// How often the status is polled while hidden in the tray.
const STATUS_REFRESH_HIDDEN: Duration = Duration::from_secs(5);
/// While hidden, wake the eframe window this often so IPC replies, the hidden
/// status refresh, and tray menu state stay in sync.
const HIDDEN_WAKE_INTERVAL: Duration = Duration::from_millis(500);
/// Step used to check the shutdown flag without delaying exit.
const WAKE_POLL_STEP: Duration = Duration::from_millis(100);
/// How often monitors and assignments are polled.
const LIST_REFRESH: Duration = Duration::from_secs(3);
/// Edge of a thumbnail image inside a tile, in points.
const TILE: f32 = 128.0;
/// Total size of a library tile: image box, padding, and two caption lines.
const TILE_CELL: Vec2 = Vec2::new(TILE + 24.0, TILE + 80.0);
/// A successful notice fades after this long; errors stay until replaced.
const NOTICE_TTL: Duration = Duration::from_secs(6);
/// Thumbnail messages processed per frame, so a large library does not stall
/// the UI while textures are uploaded.
const MAX_THUMBNAILS_PER_FRAME: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    Settings,
    Status,
}

/// A tray event forwarded from the global tray handlers into the app, so the
/// handlers can also wake a hidden window.
enum TrayEvent {
    Menu(MenuEvent),
    Icon(TrayIconEvent),
}

/// A command raised by the UI and carried out after rendering, so widgets can
/// borrow state mutably while building the frame.
enum Action {
    Send(CallKind, IpcCommand),
    PickFolder,
    StartDaemon,
    OpenConfig,
    OpenConfigFolder,
    ApplySelection {
        monitor: Option<String>,
    },
    CloseSelection,
    CloseApplyDialog,
    Clear {
        monitor: Option<String>,
        all: bool,
    },
    SaveSettings,
    ResetConfig,
    CheckUpdate,
    InstallUpdate,
    CompressVideo {
        path: PathBuf,
        width: u32,
        height: u32,
    },
    Rescan,
    DropPaths(Vec<PathBuf>),
    RequestDelete {
        path: PathBuf,
    },
    ConfirmDelete {
        path: PathBuf,
    },
    CancelDelete,
    Refresh,
    ToggleTheme,
    ToggleAccent,
    ToggleSidebar,
}

/// Bridge between `lwe_core::ipc::Payload::Status` and the window, so the
/// payload does not have to be matched in every widget.
struct StatusView {
    version: String,
    protocol: u16,
    uptime_secs: u64,
    monitors: usize,
    config_path: String,
    backend: String,
    paused: bool,
    assignments: usize,
    attached: usize,
    frame_drops: u64,
    gpu_frame_ms: Option<f32>,
    gpu_frame_max_ms: Option<f32>,
    startup_ms: Option<f32>,
    adapter: Option<String>,
}

struct LibraryView {
    folders: Vec<LibraryFolder>,
    total: Option<usize>,
    errors: Vec<String>,
}

/// The editable config plus the values it had when last loaded/saved.
struct SettingsState {
    original: config_edit::Settings,
    current: config_edit::Settings,
}

struct Notice {
    ok: bool,
    text: String,
    at: Instant,
}

/// Handles to the tray menu items, kept so their enabled state and status
/// line can follow the daemon state while the window is hidden.
struct TrayMenu {
    show: MenuItem,
    status: MenuItem,
    pause: MenuItem,
    resume: MenuItem,
    open_config: MenuItem,
    open_folder: MenuItem,
    exit: MenuItem,
}

impl TrayMenu {
    fn new() -> Self {
        Self {
            show: MenuItem::new("Show window", true, None),
            status: MenuItem::new("lwed offline", false, None),
            pause: MenuItem::new("Pause wallpaper", true, None),
            resume: MenuItem::new("Resume wallpaper", false, None),
            open_config: MenuItem::new("Open config", true, None),
            open_folder: MenuItem::new("Open config folder", true, None),
            exit: MenuItem::new("Exit", true, None),
        }
    }
}

struct LweApp {
    client: IpcClient,
    tab: Tab,
    online: bool,
    hidden: bool,
    quitting: bool,
    status: Option<StatusView>,
    monitors: Vec<MonitorInfo>,
    assignments: Vec<AssignmentEntry>,
    library: Option<LibraryView>,
    config_path: Option<PathBuf>,
    settings: Option<SettingsState>,
    /// Wallpaper spec selected in the library grid or by a drop.
    selection: Option<String>,
    /// Monitor ID to apply to; `None` means every monitor (the `[default]`
    /// assignment).
    selected_monitor: Option<String>,
    fit: Fit,
    /// True while the Apply popup (fit + target monitor) is open.
    apply_dialog: bool,
    /// Free resolution and aspect lock for Compress & resize.
    compress_width: u32,
    compress_height: u32,
    compress_maintain_aspect: bool,
    /// Video path the compress fields were last prefilled for.
    compress_prepared_for: Option<PathBuf>,
    /// Running library scan, if any.
    scan: Option<ScanHandle>,
    items: Vec<MediaItem>,
    thumbnails: HashMap<PathBuf, TextureHandle>,
    scanned_folders: Vec<PathBuf>,
    scan_errors: Vec<String>,
    folder_pick: Option<Receiver<Option<PathBuf>>>,
    update_rx: Option<Receiver<update::UpdateMessage>>,
    update_checking: bool,
    update_installing: bool,
    update_outcome: Option<update::CheckOutcome>,
    update_auto_checked: bool,
    compress_handle: Option<library::CompressHandle>,
    compress_label: Option<String>,
    video_hashes: HashMap<PathBuf, u64>,
    /// File waiting for the user to confirm permanent deletion.
    pending_delete: Option<PathBuf>,
    notice: Option<Notice>,
    dark: bool,
    use_windows_accent: bool,
    sidebar_collapsed: bool,
    /// When the current page was selected; drives the fade/slide-in.
    page_switched_at: Instant,
    palette: Palette,
    logo: Option<TextureHandle>,
    tray: Option<TrayIcon>,
    tray_menu: TrayMenu,
    /// Native window handle, used to wake eframe while the window is hidden.
    hwnd: isize,
    /// Shared with the tray handlers and wake thread so they know whether the
    /// window is hidden in the tray.
    hidden_flag: Arc<AtomicBool>,
    /// Set when the app is torn down so the wake thread can stop.
    shutdown: Arc<AtomicBool>,
    /// Tray events forwarded by the global tray handlers.
    tray_events: Receiver<TrayEvent>,
    last_tooltip: String,
    last_status: Instant,
    last_lists: Instant,
    status_in_flight: bool,
    pending_lists: usize,
}

impl LweApp {
    fn new(cc: &eframe::CreationContext<'_>, start_minimized: bool) -> Self {
        // Follow the Windows app theme on first start; the sidebar toggle can
        // still override it for the session. Dark keeps the preview tiles
        // readable regardless of the wallpaper colours.
        theme::install_fonts(&cc.egui_ctx);
        let dark = theme::system_prefers_dark();
        let use_windows_accent = true;
        let palette = theme::apply(&cc.egui_ctx, dark, use_windows_accent);
        let logo = app_icon().ok().map(|(rgba, width, height)| {
            let image =
                egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
            cc.egui_ctx
                .load_texture("lwengine-logo", image, TextureOptions::LINEAR)
        });

        let hwnd = creation_window_hwnd(cc);
        let hidden_flag = Arc::new(AtomicBool::new(start_minimized));
        let shutdown = Arc::new(AtomicBool::new(false));
        let tray_events = install_tray_handlers(hwnd);
        spawn_hidden_wake_thread(hwnd, Arc::clone(&hidden_flag), Arc::clone(&shutdown));
        let client = IpcClient::spawn();
        let tray_menu = TrayMenu::new();
        let tray = build_tray(&tray_menu);

        let mut app = Self {
            client,
            tab: Tab::Library,
            online: false,
            hidden: start_minimized,
            quitting: false,
            status: None,
            monitors: Vec::new(),
            assignments: Vec::new(),
            library: None,
            config_path: None,
            settings: None,
            selection: None,
            selected_monitor: None,
            fit: Fit::Cover,
            apply_dialog: false,
            compress_width: 1920,
            compress_height: 1080,
            compress_maintain_aspect: false,
            compress_prepared_for: None,
            scan: None,
            items: Vec::new(),
            thumbnails: HashMap::new(),
            scanned_folders: Vec::new(),
            scan_errors: Vec::new(),
            folder_pick: None,
            update_rx: None,
            update_checking: false,
            update_installing: false,
            update_outcome: None,
            update_auto_checked: false,
            compress_handle: None,
            compress_label: None,
            video_hashes: HashMap::new(),
            pending_delete: None,
            notice: None,
            dark,
            use_windows_accent,
            sidebar_collapsed: false,
            page_switched_at: Instant::now(),
            palette,
            logo,
            tray,
            tray_menu,
            hwnd,
            hidden_flag,
            shutdown,
            tray_events,
            last_tooltip: String::new(),
            last_status: Instant::now() - STATUS_REFRESH,
            last_lists: Instant::now() - LIST_REFRESH,
            status_in_flight: false,
            pending_lists: 0,
        };
        app.refresh_all();
        app
    }

    fn notice_ok(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            ok: true,
            text: text.into(),
            at: Instant::now(),
        });
    }

    fn notice_err(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            ok: false,
            text: text.into(),
            at: Instant::now(),
        });
    }

    /// Ask the daemon for everything the window shows.
    fn refresh_all(&mut self) {
        self.last_status = Instant::now();
        self.status_in_flight = true;
        self.client.send(CallKind::Status, IpcCommand::Status);

        self.last_lists = Instant::now();
        self.pending_lists = 3;
        self.client
            .send(CallKind::Monitors, IpcCommand::ListMonitors);
        self.client.send(
            CallKind::Assignments,
            IpcCommand::GetWallpaper { monitor: None },
        );
        self.client.send(CallKind::Library, IpcCommand::LibraryList);
        self.client
            .send(CallKind::ConfigPath, IpcCommand::ConfigPath);
    }

    fn refresh_if_due(&mut self) {
        let status_every = if self.hidden {
            STATUS_REFRESH_HIDDEN
        } else {
            STATUS_REFRESH
        };
        if self.last_status.elapsed() >= status_every && !self.status_in_flight {
            self.last_status = Instant::now();
            self.status_in_flight = true;
            self.client.send(CallKind::Status, IpcCommand::Status);
        }
        if !self.hidden && self.last_lists.elapsed() >= LIST_REFRESH && self.pending_lists == 0 {
            self.last_lists = Instant::now();
            self.pending_lists = 3;
            self.client
                .send(CallKind::Monitors, IpcCommand::ListMonitors);
            self.client.send(
                CallKind::Assignments,
                IpcCommand::GetWallpaper { monitor: None },
            );
            self.client.send(CallKind::Library, IpcCommand::LibraryList);
        }
    }

    fn handle_tray_events(&mut self, ctx: &Context) {
        let mut show = false;
        while let Ok(event) = self.tray_events.try_recv() {
            match event {
                TrayEvent::Menu(event) => {
                    let id = &event.id;
                    if *id == *self.tray_menu.show.id() {
                        show = true;
                    } else if *id == *self.tray_menu.pause.id() {
                        self.request_pause(ctx, true);
                    } else if *id == *self.tray_menu.resume.id() {
                        self.request_pause(ctx, false);
                    } else if *id == *self.tray_menu.open_config.id() {
                        self.open_config_file();
                    } else if *id == *self.tray_menu.open_folder.id() {
                        self.open_config_folder();
                    } else if *id == *self.tray_menu.exit.id() {
                        self.quit(ctx);
                    }
                }
                TrayEvent::Icon(event) => {
                    if tray_icon_shows_window(&event) {
                        show = true;
                    }
                }
            }
        }
        if show && !self.quitting {
            self.show_window(ctx);
        }
    }

    /// Bring the settings window back from hidden-to-tray or minimized state.
    fn show_window(&mut self, ctx: &Context) {
        self.hidden = false;
        self.hidden_flag.store(false, Ordering::Relaxed);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// Pause or resume the daemon from the tray menu.
    fn request_pause(&mut self, ctx: &Context, pause: bool) {
        if !self.online {
            self.notice_err("lwed is offline; cannot change the wallpaper state");
            return;
        }
        let command = if pause {
            IpcCommand::Pause
        } else {
            IpcCommand::Resume
        };
        self.client.send(CallKind::Action, command);
        self.notice_ok(if pause {
            "pausing wallpaper"
        } else {
            "resuming wallpaper"
        });
        ctx.request_repaint();
    }

    /// Quit the GUI process and remove the tray icon immediately so it does
    /// not linger in the notification area.
    fn quit(&mut self, ctx: &Context) {
        self.quitting = true;
        self.tray = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
        // The window may be hidden, where `request_repaint` alone cannot
        // deliver the follow-up frame that completes the close.
        wake_window(self.hwnd);
    }

    /// Config path known to the GUI, or the platform default when `lwed` has
    /// not answered yet.
    fn effective_config_path(&self) -> Option<PathBuf> {
        choose_config_path(
            self.config_path.clone(),
            lwe_core::paths::config_file().ok(),
        )
    }

    fn open_config_file(&mut self) {
        match self.effective_config_path() {
            Some(path) => {
                if let Err(error) = open_path(&path) {
                    self.notice_err(error);
                }
            }
            None => self.notice_err("the config path is not known yet"),
        }
    }

    fn open_config_folder(&mut self) {
        let Some(dir) = self
            .effective_config_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
        else {
            self.notice_err("the config path is not known yet");
            return;
        };
        if let Err(error) = std::fs::create_dir_all(&dir) {
            self.notice_err(format!("cannot create {}: {error}", dir.display()));
            return;
        }
        if let Err(error) = open_path(&dir) {
            self.notice_err(error);
        }
    }

    /// Keep the tray menu status line and Pause/Resume entries in sync with
    /// the daemon state.
    fn sync_tray_menu(&mut self) {
        let paused = self.status.as_ref().is_some_and(|status| status.paused);
        let state = tray_menu_state(self.online, paused);
        if self.tray_menu.status.text() != state.status {
            self.tray_menu.status.set_text(state.status);
        }
        if self.tray_menu.pause.is_enabled() != state.can_pause {
            self.tray_menu.pause.set_enabled(state.can_pause);
        }
        if self.tray_menu.resume.is_enabled() != state.can_resume {
            self.tray_menu.resume.set_enabled(state.can_resume);
        }
    }

    fn handle_close_request(&mut self, ctx: &Context) {
        if ctx.input(|input| input.viewport().close_requested()) && !self.quitting {
            // Closing the window only hides it: the tray icon stays and the
            // wallpaper keeps rendering.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
            self.hidden_flag.store(true, Ordering::Relaxed);
        }
    }

    fn poll_ipc(&mut self) {
        while let Some(reply) = self.client.try_recv() {
            match reply.kind {
                CallKind::Status => {
                    self.status_in_flight = false;
                    match reply.result {
                        Ok(Some(Payload::Status {
                            version,
                            protocol,
                            uptime_secs,
                            monitors,
                            config_path,
                            backend,
                            paused,
                            assignments,
                            attached,
                            frame_drops,
                            gpu_frame_ms,
                            gpu_frame_max_ms,
                            startup_ms,
                            adapter,
                        })) => {
                            self.online = true;
                            self.status = Some(StatusView {
                                version,
                                protocol,
                                uptime_secs,
                                monitors,
                                config_path: config_path.clone(),
                                backend,
                                paused,
                                assignments,
                                attached,
                                frame_drops,
                                gpu_frame_ms,
                                gpu_frame_max_ms,
                                startup_ms,
                                adapter,
                            });
                            if self.config_path.is_none() && !config_path.is_empty() {
                                self.config_path = Some(PathBuf::from(config_path));
                                self.load_settings();
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            if self.online {
                                self.notice_err(format!("lost contact with lwed: {error}"));
                            }
                            self.online = false;
                            self.status = None;
                        }
                    }
                }
                CallKind::Monitors => {
                    self.pending_lists = self.pending_lists.saturating_sub(1);
                    if let Ok(Some(Payload::Monitors { monitors })) = reply.result {
                        if monitors != self.monitors {
                            self.monitors = monitors;
                        }
                        // Drop a target that is no longer connected.
                        if let Some(selected) = &self.selected_monitor
                            && !self
                                .monitors
                                .iter()
                                .any(|monitor| monitor.id.as_str() == selected)
                        {
                            self.selected_monitor = None;
                        }
                    }
                }
                CallKind::Assignments => {
                    self.pending_lists = self.pending_lists.saturating_sub(1);
                    if let Ok(Some(Payload::Assignments { entries })) = reply.result {
                        self.assignments = entries;
                    }
                }
                CallKind::Library => {
                    self.pending_lists = self.pending_lists.saturating_sub(1);
                    match reply.result {
                        Ok(Some(Payload::Library {
                            folders,
                            total,
                            errors,
                        })) => {
                            let changed = self.library.as_ref().is_none_or(|current| {
                                current.folders.len() != folders.len()
                                    || current
                                        .folders
                                        .iter()
                                        .zip(&folders)
                                        .any(|(a, b)| a.path != b.path)
                            });
                            self.library = Some(LibraryView {
                                folders,
                                total,
                                errors,
                            });
                            if changed {
                                self.start_scan();
                            }
                        }
                        Ok(_) => {}
                        Err(error) => self.notice_err(format!("library request failed: {error}")),
                    }
                }
                CallKind::ConfigPath => {
                    if let Ok(Some(Payload::ConfigPath { path })) = reply.result {
                        let path = PathBuf::from(path);
                        if self.config_path.as_deref() != Some(path.as_path())
                            || self.settings.is_none()
                        {
                            self.config_path = Some(path);
                            self.load_settings();
                        }
                    }
                }
                CallKind::Action => {
                    match reply.result {
                        Ok(Some(Payload::Ack { message })) => self.notice_ok(message),
                        Ok(_) => self.notice_ok("done"),
                        Err(error) => self.notice_err(error),
                    }
                    // State may have changed on the daemon; pull it again. The
                    // refreshed library reply restarts the local scan if the
                    // folders changed.
                    self.refresh_all();
                }
            }
        }

        let tooltip = match (&self.status, self.online) {
            (Some(status), true) => format!(
                "LWEngine — {}{}",
                if status.paused { "paused" } else { "running" },
                if status.attached > 0 { "" } else { ", idle" }
            ),
            _ => "LWEngine — daemon offline".to_owned(),
        };
        if tooltip != self.last_tooltip {
            if let Some(tray) = &self.tray {
                let _ = tray.set_tooltip(Some(&tooltip));
            }
            self.last_tooltip = tooltip;
        }
    }

    fn load_settings(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        match config_edit::load(&path) {
            Ok(settings) => {
                self.settings = Some(SettingsState {
                    original: settings.clone(),
                    current: settings,
                });
                self.maybe_auto_update_check();
            }
            Err(error) => self.notice_err(format!("cannot read the config: {error}")),
        }
    }

    fn maybe_auto_update_check(&mut self) {
        if self.update_auto_checked {
            return;
        }
        self.update_auto_checked = true;
        let enabled = self
            .settings
            .as_ref()
            .is_some_and(|state| state.current.updates_enabled);
        if enabled {
            self.start_update_check();
        }
    }

    fn update_channel(&self) -> UpdateChannel {
        self.settings
            .as_ref()
            .map_or(UpdateChannel::Stable, |state| state.current.updates_channel)
    }

    fn start_update_check(&mut self) {
        if self.update_checking || self.update_installing {
            return;
        }
        self.update_checking = true;
        self.update_rx = Some(update::spawn_check(self.update_channel()));
    }

    fn poll_update(&mut self, ctx: &Context) {
        let event = match &self.update_rx {
            Some(rx) => match rx.try_recv() {
                Ok(message) => Some(Ok(message)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(())),
            },
            None => None,
        };
        let Some(event) = event else {
            return;
        };
        self.update_rx = None;
        match event {
            Ok(update::UpdateMessage::Checked(Ok(outcome))) => {
                self.update_checking = false;
                let tag = outcome.release.tag_name.clone();
                let newer = outcome.newer;
                self.update_outcome = Some(outcome);
                if newer {
                    self.notice_ok(format!("update available: {tag}"));
                } else {
                    self.notice_ok(format!("LWEngine is up to date ({tag})"));
                }
            }
            Ok(update::UpdateMessage::Checked(Err(error))) => {
                self.update_checking = false;
                self.notice_err(format!("update check failed: {error}"));
            }
            Ok(update::UpdateMessage::Installed(Ok(tag))) => {
                self.update_installing = false;
                self.notice_ok(format!("installer for {tag} launched"));
                self.quit(ctx);
            }
            Ok(update::UpdateMessage::Installed(Err(error))) => {
                self.update_installing = false;
                self.notice_err(format!("update install failed: {error}"));
            }
            Err(()) => {
                self.update_checking = false;
                self.update_installing = false;
                self.notice_err("update worker stopped unexpectedly");
            }
        }
    }

    fn poll_compress(&mut self) {
        let outcome = match &self.compress_handle {
            Some(handle) => match handle.events.try_recv() {
                Ok(event) => Some(Ok(event)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(())),
            },
            None => None,
        };
        let Some(outcome) = outcome else {
            return;
        };
        self.compress_handle = None;
        self.compress_label = None;
        match outcome {
            Ok(library::CompressEvent::Done {
                output,
                width,
                height,
            }) => {
                let name = file_name(&output);
                self.notice_ok(format!("compressed {name} ({width}x{height})"));
                self.scanned_folders.clear();
                self.start_scan();
            }
            Ok(library::CompressEvent::Failed(error)) => self.notice_err(error),
            Err(()) => self.notice_err("video compressor stopped unexpectedly"),
        }
    }

    /// Default the Compress & resize fields to the target monitor size when a
    /// different video becomes selected. The user can still type any size.
    fn prepare_compress_defaults(&mut self) {
        let Some(path) = self.selected_library_path() else {
            self.compress_prepared_for = None;
            return;
        };
        if self.compress_prepared_for.as_deref() == Some(path.as_path()) {
            return;
        }
        let Some(item) = self.items.iter().find(|item| item.path == path) else {
            return;
        };
        if item.kind != MediaKind::Video {
            self.compress_prepared_for = None;
            return;
        }
        self.compress_prepared_for = Some(path);
        let target = match &self.selected_monitor {
            Some(id) => self
                .monitors
                .iter()
                .find(|monitor| monitor.id.as_str() == id)
                .map(|monitor| monitor.size_px),
            None => self.monitors.first().map(|monitor| monitor.size_px),
        };
        let (width, height) = target.or(item.resolution).unwrap_or((1920, 1080));
        self.compress_width = even_dimension(width);
        self.compress_height = even_dimension(height);
        self.compress_maintain_aspect = false;
    }

    fn poll_folder_pick(&mut self) {
        let Some(rx) = &self.folder_pick else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(picked) => Some(picked),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        };
        let Some(outcome) = outcome else {
            return;
        };
        self.folder_pick = None;
        if let Some(path) = outcome {
            let path = path.to_string_lossy().into_owned();
            self.client.send(
                CallKind::Action,
                IpcCommand::LibraryAdd { path: path.clone() },
            );
            self.notice_ok(format!("adding folder {path}"));
        }
    }

    fn pick_folder(&mut self) {
        if self.folder_pick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.folder_pick = Some(rx);
        // The native dialog blocks its thread, so it runs off the UI thread.
        let spawned = std::thread::Builder::new()
            .name("lwe-gui-picker".to_owned())
            .spawn(move || {
                let picked = rfd::FileDialog::new()
                    .set_title("Add a wallpaper folder")
                    .pick_folder();
                let _ = tx.send(picked);
            });
        if let Err(error) = spawned {
            self.folder_pick = None;
            self.notice_err(format!("cannot open the folder picker: {error}"));
        }
    }

    /// Start (or restart) scanning the library folders locally.
    fn start_scan(&mut self) {
        let Some(library) = &self.library else {
            return;
        };
        let folders: Vec<PathBuf> = library
            .folders
            .iter()
            .filter(|folder| folder.exists)
            .map(|folder| PathBuf::from(&folder.path))
            .collect();
        if folders == self.scanned_folders && self.scan.is_some() {
            return;
        }
        self.scanned_folders = folders.clone();
        self.items.clear();
        self.scan_errors.clear();
        if folders.is_empty() {
            self.scan = None;
            return;
        }
        let skip: HashSet<PathBuf> = self.thumbnails.keys().cloned().collect();
        self.scan = Some(library::spawn_scan(folders, skip));
    }

    fn poll_scan(&mut self, ctx: &Context) {
        let mut events = Vec::new();
        let mut finished = false;
        if let Some(handle) = &self.scan {
            let mut thumbnails = 0;
            loop {
                match handle.events.try_recv() {
                    Ok(event) => {
                        let is_thumbnail = matches!(event, ScanEvent::Thumbnail { .. });
                        let is_done = matches!(event, ScanEvent::Done { .. });
                        events.push(event);
                        if is_thumbnail {
                            thumbnails += 1;
                            if thumbnails >= MAX_THUMBNAILS_PER_FRAME {
                                break;
                            }
                        }
                        if is_done {
                            finished = true;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
        }
        for event in events {
            match event {
                ScanEvent::Items(items) => {
                    // Keep only textures that still belong to the library.

                    let paths: HashSet<&PathBuf> = items.iter().map(|item| &item.path).collect();
                    self.thumbnails.retain(|path, _| paths.contains(path));
                    self.video_hashes.retain(|path, _| paths.contains(path));
                    self.items = items;
                }
                ScanEvent::Thumbnail { path, image, hash } => {
                    if let Some(hash) = hash {
                        self.video_hashes.insert(path.clone(), hash);
                    }
                    if let std::collections::hash_map::Entry::Vacant(slot) =
                        self.thumbnails.entry(path)
                    {
                        let name = slot
                            .key()
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "thumbnail".to_owned());
                        let texture = ctx.load_texture(
                            format!("thumb:{name}"),
                            image,
                            TextureOptions::LINEAR,
                        );
                        slot.insert(texture);
                    }
                }
                ScanEvent::Resolution { path, resolution } => {
                    if let Some(item) = self.items.iter_mut().find(|item| item.path == path) {
                        item.resolution = resolution;
                    }
                }
                ScanEvent::Done { errors } => {
                    if !errors.is_empty() {
                        self.scan_errors = errors;
                    }
                }
            }
        }
        if finished {
            self.scan = None;
        }
    }

    fn collect_dropped(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            actions.push(Action::DropPaths(dropped));
        }
    }

    fn execute(&mut self, ctx: &Context, action: Action) {
        match action {
            Action::Send(kind, command) => self.client.send(kind, command),
            Action::PickFolder => self.pick_folder(),
            Action::StartDaemon => match spawn_daemon() {
                Ok(()) => self.notice_ok("starting lwed"),
                Err(error) => self.notice_err(error),
            },
            Action::OpenConfig => self.open_config_file(),
            Action::OpenConfigFolder => self.open_config_folder(),
            Action::ApplySelection { monitor } => {
                self.apply_dialog = false;
                match self.selection.clone() {
                    Some(selection) => match parse_spec(&selection) {
                        Ok(spec) => self.apply_spec(spec, monitor),
                        Err(error) => self.notice_err(error.to_string()),
                    },
                    None => self.notice_err("select a wallpaper first"),
                }
            }
            Action::CloseSelection => {
                self.selection = None;
                self.apply_dialog = false;
            }
            Action::CloseApplyDialog => self.apply_dialog = false,
            Action::Clear { monitor, all } => {
                self.client.send(
                    CallKind::Action,
                    IpcCommand::ClearWallpaper { monitor, all },
                );
            }
            Action::SaveSettings => self.save_settings(),
            Action::ResetConfig => self.reset_config(),
            Action::CheckUpdate => self.start_update_check(),
            Action::InstallUpdate => {
                if self.update_checking || self.update_installing {
                    return;
                }
                if let Some(outcome) = &self.update_outcome {
                    let tag = outcome.release.tag_name.clone();
                    self.update_installing = true;
                    self.update_rx = Some(update::spawn_install(outcome.release.clone()));
                    self.notice_ok(format!("downloading update {tag}"));
                } else {
                    self.notice_err("check for updates first");
                }
            }
            Action::CompressVideo {
                path,
                width,
                height,
            } => {
                if self.compress_handle.is_some() {
                    self.notice_err("a compression job is already running");
                    return;
                }
                let label = file_name(&path);
                self.compress_label = Some(label.clone());
                self.compress_handle = Some(library::spawn_compress(path, width, height));
                self.notice_ok(format!("compressing {label} to {width}x{height}"));
            }
            Action::Rescan => {
                self.scanned_folders.clear();
                self.start_scan();
                self.client.send(CallKind::Library, IpcCommand::LibraryScan);
            }
            Action::DropPaths(paths) => self.handle_drops(paths),
            Action::RequestDelete { path } => {
                if self.items.iter().any(|item| item.path == path) {
                    self.pending_delete = Some(path);
                } else {
                    self.notice_err("that file is no longer in the library list");
                }
            }
            Action::ConfirmDelete { path } => self.delete_library_file(&path),
            Action::CancelDelete => self.pending_delete = None,
            Action::Refresh => self.refresh_all(),
            Action::ToggleTheme => {
                self.dark = !self.dark;
                self.palette = theme::apply(ctx, self.dark, self.use_windows_accent);
            }
            Action::ToggleAccent => {
                self.use_windows_accent = !self.use_windows_accent;
                self.palette = theme::apply(ctx, self.dark, self.use_windows_accent);
            }
            Action::ToggleSidebar => self.sidebar_collapsed = !self.sidebar_collapsed,
        }
    }

    /// Delete a library file after the confirmation modal, then clean up the
    /// grid and clear any daemon assignment that pointed at it.
    fn delete_library_file(&mut self, path: &Path) {
        self.pending_delete = None;
        if !self.items.iter().any(|item| item.path == path) {
            self.notice_err("that file is no longer in the library list");
            return;
        }
        let targets = assignment_clear_targets(&self.assignments, path);
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let name = file_name(path);
                self.notice_err(format!(
                    "cannot delete {name}: {error} (is lwed still using it?)"
                ));
                return;
            }
        }
        let removed_spec = self
            .items
            .iter()
            .find(|item| item.path == path)
            .map(spec_for_item);
        self.items.retain(|item| item.path != path);
        self.thumbnails.remove(path);
        if self.selection.as_deref() == removed_spec.as_deref() {
            self.selection = None;
        }
        for target in targets {
            let (monitor, all) = match target {
                Some(monitor) => (Some(monitor), false),
                None => (None, true),
            };
            self.client.send(
                CallKind::Action,
                IpcCommand::ClearWallpaper { monitor, all },
            );
        }
        self.notice_ok(format!("deleted {}", file_name(path)));
    }

    fn apply_spec(&mut self, spec: WallpaperSpec, monitor: Option<String>) {
        self.client.send(
            CallKind::Action,
            IpcCommand::SetWallpaper {
                monitor: monitor.clone(),
                all: monitor.is_none(),
                spec,
                fit: Some(self.fit),
            },
        );
    }

    fn handle_drops(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if path.is_dir() {
                let folder = path.to_string_lossy().into_owned();
                self.client.send(
                    CallKind::Action,
                    IpcCommand::LibraryAdd {
                        path: folder.clone(),
                    },
                );
                self.notice_ok(format!("adding folder {folder}"));
                continue;
            }
            match spec_for_path(&path) {
                Ok(spec) => {
                    self.selection = Some(spec.to_string());
                    let monitor = self.selected_monitor.clone();
                    self.apply_spec(spec, monitor);
                }
                Err(error) => self.notice_err(error),
            }
        }
    }

    fn reset_config(&mut self) {
        let path = self.config_path.clone();
        let Some(path) = path else {
            self.notice_err("the config path is not known yet");
            return;
        };
        match std::fs::remove_file(&path) {
            Ok(()) => {
                if let Ok(settings) = config_edit::load(&path) {
                    self.settings = Some(SettingsState {
                        original: settings.clone(),
                        current: settings,
                    });
                }
                self.notice_ok("config deleted; reloading lwed with defaults");
                self.client.send(CallKind::Action, IpcCommand::Reload);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Ok(settings) = config_edit::load(&path) {
                    self.settings = Some(SettingsState {
                        original: settings.clone(),
                        current: settings,
                    });
                }
                self.notice_ok("config already absent; reloading lwed with defaults");
                self.client.send(CallKind::Action, IpcCommand::Reload);
            }
            Err(error) => self.notice_err(format!("cannot delete the config: {error}")),
        }
    }

    fn save_settings(&mut self) {
        let path = self.config_path.clone();
        let Some(path) = path else {
            self.notice_err("the config path is not known yet");
            return;
        };
        let Some(state) = self.settings.as_mut() else {
            return;
        };
        match config_edit::save(&path, &state.current) {
            Ok(()) => {
                state.original = state.current.clone();
                self.notice_ok("saved config; reloading lwed");
                self.client.send(CallKind::Action, IpcCommand::Reload);
            }
            Err(error) => self.notice_err(error),
        }
    }

    fn ui_sidebar(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let p = self.palette;
        // Animate the rail width so collapse/expand slides instead of snapping.
        let expand = ctx.animate_bool_with_time_and_easing(
            egui::Id::new("sidebar_expand"),
            !self.sidebar_collapsed,
            0.24,
            theme::ease_out,
        );
        let compact = expand < 0.5;
        let width = egui::lerp(80.0..=220.0, expand);
        let side_margin = egui::lerp(8.0..=12.0, expand).round() as i8;
        let margin = egui::Margin::symmetric(side_margin, 14);
        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(width)
            .frame(egui::Frame::new().fill(p.sidebar_bg).inner_margin(margin))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let pad = ((ui.available_width() - 32.0) / 2.0).max(0.0) * (1.0 - expand);
                    ui.add_space(pad);
                    if theme::sidebar_toggle_button(ui, p, compact).clicked() {
                        actions.push(Action::ToggleSidebar);
                    }
                    if expand > 0.02 {
                        ui.add_space(2.0);
                        ui.scope(|ui| {
                            ui.multiply_opacity(expand);
                            if let Some(logo) = &self.logo {
                                ui.add(
                                    egui::Image::new(egui::load::SizedTexture::new(
                                        logo.id(),
                                        Vec2::splat(26.0),
                                    ))
                                    .corner_radius(CornerRadius::same(6)),
                                );
                            }
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("LWEngine")
                                        .font(theme::semibold(15.0))
                                        .color(p.text),
                                );
                                ui.label(RichText::new("Settings").size(11.0).color(p.muted));
                            });
                        });
                    }
                });
                ui.add_space(if compact { 12.0 } else { 16.0 });

                let items = [
                    (Tab::Library, NavIcon::Library, "Library"),
                    (Tab::Settings, NavIcon::Settings, "Settings"),
                    (Tab::Status, NavIcon::Status, "Status"),
                ];
                for (tab, icon, label) in items {
                    if theme::nav_item(ui, p, self.tab == tab, icon, label, expand).clicked()
                        && self.tab != tab
                    {
                        self.tab = tab;
                        self.page_switched_at = Instant::now();
                    }
                    ui.add_space(2.0);
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    // Status line at the very bottom.
                    let (dot, text) = if self.online {
                        (p.success, "lwed connected")
                    } else {
                        (p.danger, "lwed offline")
                    };
                    if compact {
                        let pad = ((ui.available_width() - 10.0) / 2.0).max(0.0);
                        ui.horizontal(|ui| {
                            ui.add_space(pad);
                            let (rect, response) =
                                ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 4.0, dot);
                            response.on_hover_text(text);
                        });
                    } else {
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 4.0, dot);
                            ui.label(RichText::new(text).size(12.0).color(p.muted));
                        });
                    }
                    ui.add_space(10.0);
                    theme::divider(ui, p);

                    ui.add_space(8.0);

                    let paused = self.status.as_ref().is_some_and(|status| status.paused);
                    let (label, command) = if paused {
                        ("Resume", IpcCommand::Resume)
                    } else {
                        ("Pause", IpcCommand::Pause)
                    };
                    if compact {
                        // Side by side, left to right, inside the narrow rail.
                        let pad = ((ui.available_width() - 64.0) / 2.0).max(0.0);
                        ui.horizontal(|ui| {
                            ui.add_space(pad);
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if theme::sidebar_action_button(ui, p, SidebarIcon::Refresh)
                                .on_hover_text("Refresh")
                                .clicked()
                            {
                                actions.push(Action::Refresh);
                            }
                            let icon = if paused {
                                SidebarIcon::Play
                            } else {
                                SidebarIcon::Pause
                            };
                            if theme::sidebar_action_button(ui, p, icon)
                                .on_hover_text(label)
                                .clicked()
                            {
                                actions.push(Action::Send(CallKind::Action, command));
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            if theme::secondary_button(ui, p, "Refresh").clicked() {
                                actions.push(Action::Refresh);
                            }
                            if theme::secondary_button(ui, p, label).clicked() {
                                actions.push(Action::Send(CallKind::Action, command));
                            }
                        });
                    }
                });
            });
    }

    fn ui_bottom_bar(&mut self, ctx: &Context) {
        let p = self.palette;
        TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::new()
                    .fill(p.window_bg)
                    .inner_margin(egui::Margin::symmetric(28, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| match &self.notice {
                    Some(notice) => {
                        let color = if notice.ok { p.success } else { p.danger };
                        ui.label(RichText::new(&notice.text).size(12.0).color(color));
                    }
                    None => {
                        ui.label(RichText::new("Ready").size(12.0).color(p.muted));
                    }
                });
            });
    }

    fn ui_library(&mut self, ui: &mut Ui, _actions: &mut Vec<Action>) {
        let p = self.palette;
        theme::page_header(
            ui,
            p,
            "Library",
            "Pick a wallpaper to open the side panel. Drag a file to apply it, or a folder to add it to the library.",
        );
        let duplicate_groups = library::duplicate_groups(&self.items, &self.video_hashes);
        if !duplicate_groups.is_empty() {
            ui.add_space(10.0);
            theme::card(ui, p, |ui| {
                theme::section_title(ui, p, "Duplicate videos");
                ui.label(
                    RichText::new(
                        "Same video detected by name or preview. Smaller resolution is listed first; larger resolution is below.",
                    )
                    .size(12.0)
                    .color(p.muted),
                );
                ui.add_space(4.0);
                for (group_index, group) in duplicate_groups.iter().enumerate() {
                    if group_index > 0 {
                        theme::divider(ui, p);
                        ui.add_space(4.0);
                    }
                    if let Some(&first_index) = group.first()
                        && let Some(first) = self.items.get(first_index)
                    {
                        let title = library::normalized_title(&first.name);
                        ui.label(
                            RichText::new(format!(
                                "{title} ({} versions, smaller to larger)",
                                group.len()
                            ))
                            .size(12.0)
                            .color(p.muted),
                        );
                    }
                    ui.add_space(2.0);
                    for &index in group {
                        let Some(item) = self.items.get(index) else {
                            continue;
                        };
                        let spec = spec_for_item(item);
                        let selected = self.selection.as_deref() == Some(spec.as_str());
                        let item_name = item.name.clone();
                        let item_path = item.path.clone();
                        let resolution = item.resolution;
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 44.0),
                            egui::Sense::click(),
                        );
                        let hovered = response.hovered();
                        let painter = ui.painter();
                        let bg = if selected {
                            if p.dark {
                                Color32::from_rgb(0x30, 0x30, 0x30)
                            } else {
                                Color32::from_rgb(0xef, 0xf5, 0xfb)
                            }
                        } else if hovered {
                            p.card_hover
                        } else if p.dark {
                            Color32::from_rgb(0x22, 0x22, 0x22)
                        } else {
                            Color32::from_rgb(0xf3, 0xf3, 0xf3)
                        };
                        let stroke = if selected {
                            Stroke::new(1.5_f32, p.accent)
                        } else {
                            Stroke::new(1.0_f32, p.border)
                        };
                        painter.rect(rect, CornerRadius::same(6), bg, stroke, StrokeKind::Inside);
                        let thumb_rect = egui::Rect::from_min_size(
                            rect.min + egui::vec2(6.0, 4.0),
                            Vec2::splat(36.0),
                        );
                        painter.rect_filled(
                            thumb_rect,
                            CornerRadius::same(4),
                            if p.dark {
                                Color32::from_rgb(0x18, 0x18, 0x18)
                            } else {
                                Color32::from_rgb(0xe8, 0xe8, 0xe8)
                            },
                        );
                        if let Some(texture) = self.thumbnails.get(&item_path) {
                            let size = fit_into(texture.size_vec2(), Vec2::splat(36.0));
                            let target = egui::Rect::from_center_size(thumb_rect.center(), size);
                            painter.with_clip_rect(thumb_rect).image(
                                texture.id(),
                                target,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                Color32::WHITE,
                            );
                        }
                        painter.text(
                            egui::pos2(rect.min.x + 52.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            truncate_name(&item_name, 58),
                            FontId::new(13.0, egui::FontFamily::Proportional),
                            p.text,
                        );
                        let (res_text, res_color) = match resolution {
                            Some((width, height)) => (format!("{width}x{height}"), p.accent),
                            None => ("unknown resolution".to_owned(), p.muted),
                        };
                        painter.text(
                            egui::pos2(rect.max.x - 12.0, rect.center().y),
                            Align2::RIGHT_CENTER,
                            res_text,
                            FontId::new(12.0, egui::FontFamily::Proportional),
                            res_color,
                        );
                        if response.clicked() {
                            self.selection = Some(spec);
                        }
                        response.on_hover_text(item_path.display().to_string());
                    }
                }
            });
        }

        ui.add_space(12.0);
        if self.scan.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Scanning library…").color(p.muted));
            });
        }
        for error in &self.scan_errors {
            ui.colored_label(p.danger, error);
        }
        if self.items.is_empty() {
            if self.scan.is_none() {
                ui.label(RichText::new("No wallpapers in the library folders.").color(p.muted));
            }
            return;
        }

        ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for item in &self.items {
                        let spec = spec_for_item(item);
                        let selected = self.selection.as_deref() == Some(spec.as_str());
                        let (rect, response) =
                            ui.allocate_exact_size(TILE_CELL, egui::Sense::click());
                        let hovered = response.hovered();
                        let painter = ui.painter();
                        let bg = if selected {
                            if p.dark {
                                Color32::from_rgb(0x30, 0x30, 0x30)
                            } else {
                                Color32::from_rgb(0xef, 0xf5, 0xfb)
                            }
                        } else if hovered {
                            p.card_hover
                        } else {
                            p.card_bg
                        };
                        let stroke = if selected {
                            Stroke::new(2.0_f32, p.accent)
                        } else {
                            Stroke::new(1.0_f32, p.border)
                        };
                        painter.rect(
                            rect,
                            CornerRadius::same(CARD_RADIUS),
                            bg,
                            stroke,
                            StrokeKind::Inside,
                        );
                        let image_rect = egui::Rect::from_min_size(
                            rect.min + egui::vec2(12.0, 12.0),
                            Vec2::splat(TILE),
                        );
                        painter.rect_filled(
                            image_rect,
                            CornerRadius::same(6),
                            if p.dark {
                                Color32::from_rgb(0x22, 0x22, 0x22)
                            } else {
                                Color32::from_rgb(0xe8, 0xe8, 0xe8)
                            },
                        );
                        if let Some(texture) = self.thumbnails.get(&item.path) {
                            let size = fit_into(texture.size_vec2(), Vec2::splat(TILE));
                            let target = egui::Rect::from_center_size(image_rect.center(), size);
                            painter.with_clip_rect(image_rect).image(
                                texture.id(),
                                target,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                Color32::WHITE,
                            );
                        } else {
                            painter.text(
                                image_rect.center(),
                                Align2::CENTER_CENTER,
                                item.kind.label(),
                                theme::semibold(13.0),
                                p.muted,
                            );
                        }
                        let caption = truncate_name(&file_name(&item.path), 17);
                        painter.text(
                            egui::pos2(rect.center().x, image_rect.bottom() + 15.0),
                            Align2::CENTER_CENTER,
                            caption,
                            FontId::new(12.0, egui::FontFamily::Proportional),
                            p.text,
                        );
                        let details = match (item.kind, item.resolution) {
                            (MediaKind::Video, Some((width, height))) => {
                                format!("VIDEO {width}x{height}")
                            }
                            _ => item.kind.label().to_owned(),
                        };
                        painter.text(
                            egui::pos2(rect.center().x, image_rect.bottom() + 33.0),
                            Align2::CENTER_CENTER,
                            details,
                            FontId::new(11.0, egui::FontFamily::Proportional),
                            p.muted,
                        );
                        if response.clicked() {
                            self.selection = Some(spec.clone());
                        }
                        response.on_hover_text(item.path.display().to_string());
                    }
                });
            });
    }

    fn ui_monitors_content(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = self.palette;
        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Assignment target");
            ui.add_space(6.0);
            let target_choice = egui::ComboBox::from_id_salt("assign_target")
                .width(280.0)
                .selected_text(match &self.selected_monitor {
                    Some(id) => self.monitor_label(id),
                    None => "All monitors (default)".to_owned(),
                })
                .show_ui(ui, |ui| {
                    let mut choice = self.selected_monitor.clone();
                    ui.selectable_value(&mut choice, None, "All monitors (default)");
                    for monitor in &self.monitors {
                        ui.selectable_value(
                            &mut choice,
                            Some(monitor.id.as_str().to_owned()),
                            format!("{} ({})", monitor.name, monitor.id),
                        );
                    }
                    choice
                });
            if let Some(choice) = target_choice.inner
                && target_choice.response.changed()
            {
                self.selected_monitor = choice;
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("Drag-and-drop uses this target; the Apply popup picks its own.")
                    .size(12.0)
                    .color(p.muted),
            );
        });

        ui.add_space(10.0);

        if self.monitors.is_empty() {
            theme::card(ui, p, |ui| {
                ui.label(
                    RichText::new("No monitors reported yet. Is lwed running?").color(p.muted),
                );
                ui.add_space(8.0);
                if theme::secondary_button(ui, p, "Refresh").clicked() {
                    actions.push(Action::Send(CallKind::Monitors, IpcCommand::ListMonitors));
                }
            });
            return;
        }

        for monitor in &self.monitors {
            let id = monitor.id.as_str().to_owned();
            let entry = self
                .assignments
                .iter()
                .find(|entry| entry.monitor.as_deref() == Some(id.as_str()));
            let assigned = entry.and_then(|entry| entry.spec.as_ref()).is_some();
            theme::card(ui, p, |ui| {
                ui.horizontal(|ui| {
                    theme::section_title(ui, p, &monitor.name);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if assigned {
                            theme::badge(ui, "assigned", p.success);
                        } else {
                            theme::badge(ui, "no wallpaper", p.muted);
                        }
                    });
                });
                ui.label(RichText::new(&id).size(12.0).color(p.muted));
                let mut details = format!(
                    "{}×{} at scale {:.2}",
                    monitor.size_px.0, monitor.size_px.1, monitor.scale
                );
                if let Some(hz) = monitor.refresh_hz {
                    details.push_str(&format!(", {hz:.0} Hz"));
                }
                details.push_str(&format!(
                    ", position {},{}",
                    monitor.position.0, monitor.position.1
                ));
                ui.label(RichText::new(details).size(12.0).color(p.muted));

                ui.add_space(8.0);
                match entry.and_then(|entry| entry.spec.as_ref().map(|spec| (entry, spec))) {
                    Some((entry, spec)) => {
                        let fit = entry.fit.map(|fit| format!(" ({fit})")).unwrap_or_default();
                        ui.label(
                            RichText::new(format!("Wallpaper: {spec}{fit} [{}]", entry.scope))
                                .size(13.0)
                                .color(p.text),
                        );
                    }
                    None => {
                        ui.label(RichText::new("Wallpaper: none").size(13.0).color(p.muted));
                    }
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::secondary_button(ui, p, "Assign selected").clicked() {
                        actions.push(Action::ApplySelection {
                            monitor: Some(id.clone()),
                        });
                    }
                    if theme::secondary_button(ui, p, "Clear").clicked() {
                        actions.push(Action::Clear {
                            monitor: Some(id.clone()),
                            all: false,
                        });
                    }
                });
            });
            ui.add_space(10.0);
        }

        if let Some(default_entry) = self
            .assignments
            .iter()
            .find(|entry| entry.monitor.is_none())
        {
            theme::card(ui, p, |ui| {
                theme::section_title(ui, p, "Default assignment ([default])");
                ui.add_space(6.0);
                match &default_entry.spec {
                    Some(spec) => {
                        let fit = default_entry
                            .fit
                            .map(|fit| format!(" ({fit})"))
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!("{spec}{fit}"))
                                .size(13.0)
                                .color(p.text),
                        );
                    }
                    None => {
                        ui.label(RichText::new("none").size(13.0).color(p.muted));
                    }
                }
            });
        }
    }

    fn ui_power_media_content(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = self.palette;
        if self.settings.is_none() {
            theme::card(ui, p, |ui| {
                ui.label(RichText::new("Loading config…").color(p.muted));
            });
            return;
        }

        let config_path = self.config_path.clone();
        let update_checking = self.update_checking;
        let update_installing = self.update_installing;
        let update_outcome = self.update_outcome.as_ref().map(|outcome| {
            (
                outcome.newer,
                outcome.release.tag_name.clone(),
                outcome
                    .release
                    .body
                    .as_deref()
                    .map(|body| body.chars().take(400).collect::<String>()),
            )
        });
        let Some(state) = self.settings.as_mut() else {
            return;
        };
        let current = &mut state.current;

        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Power rules");
            ui.add_space(8.0);
            theme::setting_row(
                ui,
                p,
                "Pause in fullscreen",
                "Pause while a fullscreen app is active.",
                |ui| {
                    theme::toggle(ui, p, &mut current.pause_on_fullscreen);
                },
            );
            theme::divider(ui, p);
            theme::setting_row(
                ui,
                p,
                "Battery pause threshold",
                "Pause on battery below this percentage. 0 disables the rule.",
                |ui| {
                    ui.add(
                        egui::DragValue::new(&mut current.pause_on_battery_below)
                            .range(0..=100u8)
                            .suffix(" %"),
                    );
                },
            );
            theme::divider(ui, p);
            theme::setting_row(
                ui,
                p,
                "Crossfade",
                "Fades between wallpapers and playlist items. 0 cuts.",
                |ui| {
                    ui.add(
                        egui::DragValue::new(&mut current.crossfade_ms)
                            .range(0..=lwe_core::config::MAX_CROSSFADE_MS)
                            .speed(10)
                            .suffix(" ms"),
                    );
                },
            );
        });

        ui.add_space(10.0);
        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Media");
            ui.add_space(8.0);
            theme::setting_row(
                ui,
                p,
                "Max video height",
                "0 follows the monitor height (FR-2.9).",
                |ui| {
                    ui.add(
                        egui::DragValue::new(&mut current.max_height)
                            .range(0..=lwe_core::config::MAX_MEDIA_HEIGHT)
                            .speed(10)
                            .suffix(" px"),
                    );
                },
            );
            theme::divider(ui, p);
            theme::setting_row(
                ui,
                p,
                "Hardware decode",
                "Prefer the GPU decoder when the codec supports it.",
                |ui| {
                    egui::ComboBox::from_id_salt("hw_decode")
                        .selected_text(current.hw_decode.as_str())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut current.hw_decode, HwDecode::Auto, "auto");
                            ui.selectable_value(&mut current.hw_decode, HwDecode::Off, "off");
                        });
                },
            );
        });

        ui.add_space(10.0);
        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Updates");
            ui.add_space(8.0);
            theme::setting_row(
                ui,
                p,
                "Check for updates automatically",
                "Opt-in network check against GitHub releases (NFR-9). Off by default.",
                |ui| {
                    theme::toggle(ui, p, &mut current.updates_enabled);
                },
            );
            theme::divider(ui, p);
            theme::setting_row(
                ui,
                p,
                "Update channel",
                "Stable ignores prereleases; Beta includes release candidates.",
                |ui| {
                    egui::ComboBox::from_id_salt("updates_channel")
                        .selected_text(current.updates_channel.as_str())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut current.updates_channel,
                                UpdateChannel::Stable,
                                "stable",
                            );
                            ui.selectable_value(
                                &mut current.updates_channel,
                                UpdateChannel::Beta,
                                "beta",
                            );
                        });
                },
            );
            theme::divider(ui, p);
            ui.horizontal_wrapped(|ui| {
                let idle = !update_checking && !update_installing;
                if theme::primary_button_enabled(ui, p, idle, "Check now").clicked() {
                    actions.push(Action::CheckUpdate);
                }
                if let Some((true, _, _)) = &update_outcome
                    && theme::primary_button_enabled(ui, p, idle, "Download & install").clicked()
                {
                    actions.push(Action::InstallUpdate);
                }
                if update_checking {
                    ui.spinner();
                    ui.label(RichText::new("Checking...").color(p.muted));
                } else if update_installing {
                    ui.spinner();
                    ui.label(RichText::new("Downloading installer...").color(p.muted));
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Installed version: {} ({})",
                    lwe_core::VERSION,
                    lwe_core::RELEASE_TAG
                ))
                .size(12.0)
                .color(p.muted),
            );
            if let Some((newer, tag, body)) = &update_outcome {
                if *newer {
                    ui.label(
                        RichText::new(format!("Update available: {tag}"))
                            .size(13.0)
                            .color(p.accent),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("Up to date (latest release {tag})."))
                            .size(12.0)
                            .color(p.muted),
                    );
                }
                if *newer
                    && let Some(body) = body
                    && !body.trim().is_empty()
                {
                    ui.add_space(4.0);
                    ui.label(RichText::new(body.trim()).size(12.0).color(p.muted));
                }
            }
        });

        let dirty = state.current != state.original;
        ui.add_space(10.0);
        theme::card(ui, p, |ui| {
            ui.horizontal(|ui| {
                if theme::primary_button_enabled(ui, p, dirty, "Save & Reload").clicked() {
                    actions.push(Action::SaveSettings);
                }
                ui.add_enabled_ui(dirty, |ui| {
                    if theme::secondary_button(ui, p, "Revert").clicked() {
                        state.current = state.original.clone();
                    }
                });
                if theme::secondary_button(ui, p, "Open config file").clicked() {
                    actions.push(Action::OpenConfig);
                }
                if theme::secondary_button(ui, p, "Open config folder").clicked() {
                    actions.push(Action::OpenConfigFolder);
                }
                if theme::secondary_button(ui, p, "Reset config").clicked() {
                    actions.push(Action::ResetConfig);
                }
            });
            ui.add_space(6.0);
            if dirty {
                ui.label(
                    RichText::new("Unsaved changes — not applied until you save.")
                        .color(p.warning)
                        .size(12.0),
                );
            } else {
                ui.label(
                    RichText::new("No unsaved changes.")
                        .color(p.muted)
                        .size(12.0),
                );
            }
            if let Some(path) = &config_path {
                ui.label(
                    RichText::new(format!("Config: {}", path.display()))
                        .color(p.muted)
                        .size(12.0),
                );
            }
        });
    }

    fn ui_settings(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = self.palette;
        theme::page_header(
            ui,
            p,
            "Settings",
            "Appearance, library folders, monitors, power rules, media, and updates.",
        );

        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Appearance");
            ui.add_space(8.0);
            theme::setting_row(
                ui,
                p,
                "Dark mode",
                "Use the dark Fluent theme for this session.",
                |ui| {
                    let mut dark = self.dark;
                    if theme::toggle(ui, p, &mut dark).changed() {
                        actions.push(Action::ToggleTheme);
                    }
                },
            );
            theme::divider(ui, p);
            theme::setting_row(
                ui,
                p,
                "Windows accent",
                "Use the Windows accent colour for buttons and highlights.",
                |ui| {
                    let mut accent = self.use_windows_accent;
                    if theme::toggle(ui, p, &mut accent).changed() {
                        actions.push(Action::ToggleAccent);
                    }
                },
            );
        });

        ui.add_space(10.0);
        theme::card(ui, p, |ui| {
            ui.horizontal(|ui| {
                theme::section_title(ui, p, "Library folders");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::primary_button(ui, p, "Add folder…").clicked() {
                        actions.push(Action::PickFolder);
                    }
                    if theme::secondary_button(ui, p, "Scan").clicked() {
                        actions.push(Action::Rescan);
                    }
                });
            });
            ui.add_space(4.0);
            match &self.library {
                Some(library) if !library.folders.is_empty() => {
                    for folder in &library.folders {
                        ui.horizontal(|ui| {
                            if folder.exists {
                                theme::badge(ui, "ok", p.success);
                            } else {
                                theme::badge(ui, "missing", p.danger);
                            }
                            ui.label(RichText::new(&folder.path).size(13.0).color(p.text));
                            if let Some(files) = folder.files {
                                ui.label(
                                    RichText::new(format!("{files} files"))
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::secondary_button(ui, p, "Remove").clicked() {
                                    actions.push(Action::Send(
                                        CallKind::Action,
                                        IpcCommand::LibraryRemove {
                                            path: folder.path.clone(),
                                        },
                                    ));
                                }
                            });
                        });
                    }
                }
                Some(_) => {
                    ui.label(RichText::new("No library folders yet.").color(p.muted));
                }
                None => {
                    ui.label(RichText::new("Waiting for the daemon…").color(p.muted));
                }
            }
            if let Some(library) = &self.library {
                if let Some(total) = library.total {
                    ui.label(
                        RichText::new(format!("Daemon counted {total} supported files."))
                            .size(12.0)
                            .color(p.muted),
                    );
                }
                for error in &library.errors {
                    ui.colored_label(p.danger, error);
                }
            }
        });

        ui.add_space(10.0);
        theme::section_title(ui, p, "Monitors");
        ui.add_space(6.0);
        self.ui_monitors_content(ui, actions);

        ui.add_space(10.0);
        theme::section_title(ui, p, "Power & Media");
        ui.add_space(6.0);
        self.ui_power_media_content(ui, actions);
    }

    /// Right-hand inspector that slides in only while a wallpaper is selected.
    fn ui_selected_panel(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let p = self.palette;
        let t = ctx.animate_bool_with_time_and_easing(
            egui::Id::new("selection_panel_open"),
            self.selection.is_some(),
            0.22,
            theme::ease_out,
        );
        if t <= 0.01 {
            return;
        }
        if t < 1.0 {
            ctx.request_repaint();
        }
        let width = egui::lerp(0.0..=320.0, t);
        egui::SidePanel::right("selection_panel")
            .resizable(false)
            .exact_width(width)
            .frame(
                egui::Frame::new()
                    .fill(p.card_bg)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.multiply_opacity(t);
                ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .show(ui, |ui| self.ui_selected_panel_contents(ui, actions));
            });
    }

    fn ui_selected_panel_contents(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = self.palette;
        ui.horizontal(|ui| {
            theme::section_title(ui, p, "Wallpaper");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::secondary_button(ui, p, "Close").clicked() {
                    actions.push(Action::CloseSelection);
                }
            });
        });
        ui.add_space(6.0);

        let Some(path) = self.selected_library_path() else {
            ui.label(RichText::new("Select a wallpaper from the library.").color(p.muted));
            return;
        };
        let item = self.items.iter().find(|item| item.path == path);
        let name = item
            .map(|item| item.name.clone())
            .unwrap_or_else(|| file_name(&path));
        let kind_text = match item.map(|item| (item.kind, item.resolution)) {
            Some((MediaKind::Video, Some((width, height)))) => format!("VIDEO {width}x{height}"),
            Some((kind, _)) => kind.label().to_owned(),
            None => String::new(),
        };
        let is_video = item.is_some_and(|item| item.kind == MediaKind::Video);

        ui.label(
            RichText::new(&name)
                .font(theme::semibold(14.0))
                .color(p.text),
        );
        if !kind_text.is_empty() {
            ui.label(RichText::new(kind_text).size(11.0).color(p.muted));
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(path.display().to_string())
                .monospace()
                .size(11.0)
                .color(p.muted),
        );
        ui.add_space(10.0);
        if theme::primary_button(ui, p, "Apply…").clicked() {
            self.apply_dialog = true;
        }
        ui.add_space(10.0);
        theme::divider(ui, p);

        theme::section_title(ui, p, "Compress & resize");
        ui.add_space(4.0);
        if is_video {
            ui.label(
                RichText::new(
                    "Any resolution. The output is center-cropped to fill the frame, so there are no black bars.",
                )
                .size(11.0)
                .color(p.muted),
            );
            ui.add_space(6.0);
            let old_width = self.compress_width;
            let old_height = self.compress_height;
            let mut width_changed = false;
            let mut height_changed = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Width").size(12.0).color(p.muted));
                width_changed = ui
                    .add(
                        egui::DragValue::new(&mut self.compress_width)
                            .range(2..=7680)
                            .speed(1.0)
                            .suffix(" px"),
                    )
                    .changed();
                ui.label(RichText::new("Height").size(12.0).color(p.muted));
                height_changed = ui
                    .add(
                        egui::DragValue::new(&mut self.compress_height)
                            .range(2..=7680)
                            .speed(1.0)
                            .suffix(" px"),
                    )
                    .changed();
            });
            if self.compress_maintain_aspect && old_width > 0 && old_height > 0 {
                if width_changed {
                    let scaled = (u64::from(self.compress_width) * u64::from(old_height)
                        + u64::from(old_width) / 2)
                        / u64::from(old_width);
                    self.compress_height = even_dimension(scaled.min(u64::from(u32::MAX)) as u32);
                } else if height_changed {
                    let scaled = (u64::from(self.compress_height) * u64::from(old_width)
                        + u64::from(old_height) / 2)
                        / u64::from(old_height);
                    self.compress_width = even_dimension(scaled.min(u64::from(u32::MAX)) as u32);
                }
            }
            ui.checkbox(
                &mut self.compress_maintain_aspect,
                RichText::new("Maintain aspect ratio")
                    .size(12.0)
                    .color(p.text),
            );
            ui.add_space(6.0);
            let compress_busy = self.compress_handle.is_some();
            let width = even_dimension(self.compress_width);
            let height = even_dimension(self.compress_height);
            ui.add_enabled_ui(!compress_busy, |ui| {
                if theme::secondary_button(ui, p, "Compress & resize").clicked() {
                    actions.push(Action::CompressVideo {
                        path: path.clone(),
                        width,
                        height,
                    });
                }
            });
        } else {
            ui.label(
                RichText::new("Select a video to compress it.")
                    .size(12.0)
                    .color(p.muted),
            );
        }
        if let Some(label) = &self.compress_label {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(format!("Compressing {label}..."))
                        .size(12.0)
                        .color(p.muted),
                );
            });
        }
        ui.add_space(10.0);
        theme::divider(ui, p);
        theme::section_title(ui, p, "Actions");
        ui.add_space(6.0);
        if theme::secondary_button(ui, p, "Clear all wallpapers").clicked() {
            actions.push(Action::Clear {
                monitor: None,
                all: true,
            });
        }
        ui.add_space(4.0);
        if theme::secondary_button_colored(ui, p, "Delete file…", p.danger).clicked() {
            actions.push(Action::RequestDelete { path });
        }
    }

    /// Popup with the fit mode and target monitor, opened from the Apply button.
    fn ui_apply_modal(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        if !self.apply_dialog {
            return;
        }
        let p = self.palette;
        let monitors: Vec<(String, String)> = self
            .monitors
            .iter()
            .map(|monitor| {
                (
                    monitor.id.as_str().to_owned(),
                    format!(
                        "{} ({}x{})",
                        monitor.name, monitor.size_px.0, monitor.size_px.1
                    ),
                )
            })
            .collect();
        let target_text = match &self.selected_monitor {
            Some(id) => self.monitor_label(id),
            None => "All monitors".to_owned(),
        };
        let selection_name = self
            .selected_library_path()
            .map(|path| file_name(&path))
            .unwrap_or_else(|| "Selected wallpaper".to_owned());
        let mut apply = false;
        let modal = egui::Modal::new(egui::Id::new("apply_wallpaper_modal")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(
                RichText::new("Apply wallpaper")
                    .font(theme::semibold(20.0))
                    .color(p.text),
            );
            ui.label(RichText::new(selection_name).size(12.0).color(p.muted));
            ui.add_space(10.0);
            ui.label(RichText::new("Fit").size(12.0).color(p.muted));
            egui::ComboBox::from_id_salt("apply_fit")
                .width(ui.available_width())
                .selected_text(self.fit.as_str())
                .show_ui(ui, |ui| {
                    for fit in [Fit::Cover, Fit::Contain, Fit::Stretch, Fit::Center] {
                        ui.selectable_value(&mut self.fit, fit, fit.as_str());
                    }
                });
            ui.add_space(8.0);
            ui.label(RichText::new("Target monitor").size(12.0).color(p.muted));
            egui::ComboBox::from_id_salt("apply_target")
                .width(ui.available_width())
                .selected_text(target_text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.selected_monitor, None, "All monitors");
                    for (id, label) in &monitors {
                        ui.selectable_value(&mut self.selected_monitor, Some(id.clone()), label);
                    }
                });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if theme::primary_button(ui, p, "Apply").clicked() {
                    apply = true;
                }
                if theme::secondary_button(ui, p, "Cancel").clicked() {
                    actions.push(Action::CloseApplyDialog);
                }
            });
        });
        if apply {
            let monitor = self.selected_monitor.clone();
            actions.push(Action::ApplySelection { monitor });
        }
        if modal.should_close() {
            actions.push(Action::CloseApplyDialog);
        }
    }

    fn ui_status(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = self.palette;
        theme::page_header(ui, p, "Status", "Live view of the running lwed daemon.");
        if !self.online {
            theme::card(ui, p, |ui| {
                ui.label(RichText::new("lwed is not running or not reachable.").color(p.danger));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, p, "Start lwed").clicked() {
                        actions.push(Action::StartDaemon);
                    }
                    if theme::secondary_button(ui, p, "Retry").clicked() {
                        actions.push(Action::Send(CallKind::Status, IpcCommand::Status));
                    }
                });
            });
            return;
        }

        let Some(status) = &self.status else {
            theme::card(ui, p, |ui| {
                ui.label(RichText::new("Waiting for status…").color(p.muted));
            });
            return;
        };

        theme::card(ui, p, |ui| {
            theme::section_title(ui, p, "Daemon");
            ui.add_space(8.0);
            egui::Grid::new("status_grid")
                .num_columns(2)
                .spacing([24.0, 8.0])
                .show(ui, |ui| {
                    stat_row(
                        ui,
                        p,
                        "Version",
                        &format!("{} (protocol {})", status.version, status.protocol),
                    );
                    stat_row(ui, p, "Backend", &status.backend);
                    stat_row(
                        ui,
                        p,
                        "Adapter",
                        status.adapter.as_deref().unwrap_or("unknown"),
                    );
                    stat_row(
                        ui,
                        p,
                        "State",
                        if status.paused { "paused" } else { "rendering" },
                    );
                    stat_row(ui, p, "Uptime", &format_uptime(status.uptime_secs));
                    stat_row(ui, p, "Monitors", &status.monitors.to_string());
                    stat_row(
                        ui,
                        p,
                        "Wallpapers",
                        &format!(
                            "{} assigned, {} rendering",
                            status.assignments, status.attached
                        ),
                    );
                    stat_row(ui, p, "Frame drops", &status.frame_drops.to_string());
                    stat_row(
                        ui,
                        p,
                        "GPU frame",
                        &match status.gpu_frame_ms {
                            Some(ms) => format!(
                                "{ms:.2} ms average, {:.2} ms worst",
                                status.gpu_frame_max_ms.unwrap_or(ms)
                            ),
                            None => "unavailable (no GPU content or no timestamps)".to_owned(),
                        },
                    );
                    stat_row(
                        ui,
                        p,
                        "Startup",
                        &match status.startup_ms {
                            Some(ms) => format!("{ms:.0} ms to first frame"),
                            None => "no wallpaper shown yet".to_owned(),
                        },
                    );
                    stat_row(ui, p, "Config", &status.config_path);
                });
        });

        ui.add_space(10.0);
        theme::card(ui, p, |ui| {
            ui.horizontal(|ui| {
                if status.paused {
                    if theme::primary_button(ui, p, "Resume").clicked() {
                        actions.push(Action::Send(CallKind::Action, IpcCommand::Resume));
                    }
                } else if theme::primary_button(ui, p, "Pause").clicked() {
                    actions.push(Action::Send(CallKind::Action, IpcCommand::Pause));
                }
                if theme::secondary_button(ui, p, "Reload config").clicked() {
                    actions.push(Action::Send(CallKind::Action, IpcCommand::Reload));
                }
                if theme::secondary_button(ui, p, "Refresh").clicked() {
                    actions.push(Action::Send(CallKind::Status, IpcCommand::Status));
                }
            });
        });
    }

    fn selected_library_path(&self) -> Option<PathBuf> {
        let selection = self.selection.as_deref()?;
        self.items
            .iter()
            .find(|item| spec_for_item(item) == selection)
            .map(|item| item.path.clone())
    }

    fn ui_delete_modal(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let p = self.palette;
        let Some(path) = self.pending_delete.clone() else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::new("delete_file_modal")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.label(
                RichText::new("Delete wallpaper file?")
                    .font(theme::semibold(20.0))
                    .color(p.text),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(path.display().to_string())
                    .monospace()
                    .size(12.0)
                    .color(p.muted),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("This permanently deletes the file from disk and cannot be undone.")
                    .size(13.0)
                    .color(p.text),
            );
            ui.label(
                RichText::new("Assignments pointing to this file will be cleared.")
                    .size(12.0)
                    .color(p.muted),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::danger_button(ui, "Delete file").clicked() {
                    actions.push(Action::ConfirmDelete { path: path.clone() });
                }
                if theme::secondary_button(ui, p, "Cancel").clicked() {
                    actions.push(Action::CancelDelete);
                }
            });
        });
        if modal.should_close() {
            actions.push(Action::CancelDelete);
        }
    }

    fn monitor_label(&self, id: &str) -> String {
        self.monitors
            .iter()
            .find(|monitor| monitor.id.as_str() == id)
            .map(|monitor| format!("{} ({})", monitor.name, id))
            .unwrap_or_else(|| id.to_owned())
    }
}

impl App for LweApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);
        self.poll_ipc();
        self.poll_folder_pick();
        self.poll_scan(ctx);
        self.poll_update(ctx);
        self.poll_compress();
        self.handle_close_request(ctx);
        if self.hidden {
            // eframe force-shows the window after its first painted frame, so
            // re-assert the hidden state on every hidden frame (notably for a
            // `--minimized` start).
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.refresh_if_due();
        self.sync_tray_menu();

        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.ok && notice.at.elapsed() > NOTICE_TTL)
        {
            self.notice = None;
        }

        let mut actions = Vec::new();
        self.collect_dropped(ctx, &mut actions);

        // While hidden in the tray only the timers above need to run.
        if !self.hidden {
            self.prepare_compress_defaults();
            let p = self.palette;
            self.ui_sidebar(ctx, &mut actions);
            self.ui_selected_panel(ctx, &mut actions);
            self.ui_bottom_bar(ctx);
            let tab = self.tab;
            // Fade and slide the page in after switching tabs.
            let page_t = theme::ease_out(
                (self.page_switched_at.elapsed().as_secs_f32() / 0.22).clamp(0.0, 1.0),
            );
            if page_t < 1.0 {
                ctx.request_repaint();
            }
            CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(p.window_bg)
                        .inner_margin(egui::Margin::symmetric(28, 18)),
                )
                .show(ctx, |ui| {
                    ui.multiply_opacity(page_t);
                    ui.add_space((1.0 - page_t) * 12.0);
                    match tab {
                        Tab::Library => self.ui_library(ui, &mut actions),
                        Tab::Settings => {
                            ScrollArea::vertical()
                                .auto_shrink([false; 2])
                                .show(ui, |ui| self.ui_settings(ui, &mut actions));
                        }
                        Tab::Status => {
                            ScrollArea::vertical()
                                .auto_shrink([false; 2])
                                .show(ui, |ui| self.ui_status(ui, &mut actions));
                        }
                    }
                });
            self.ui_apply_modal(ctx, &mut actions);
            self.ui_delete_modal(ctx, &mut actions);
        }

        for action in actions {
            self.execute(ctx, action);
        }

        if self.hidden {
            // Request an immediate follow-up frame so a `--minimized` start
            // hides again right after eframe's first frame; while genuinely
            // hidden this request waits until the wake thread posts WM_PAINT.
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

impl Drop for LweApp {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

/// Build the tray icon and attach the menu described by `items`. Returns
/// `None` when the platform refuses a tray icon (the settings window still
/// works).
fn build_tray(items: &TrayMenu) -> Option<TrayIcon> {
    let menu = Menu::new();
    let appended = (|| -> Result<(), ()> {
        menu.append(&items.show).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&items.status).map_err(|_| ())?;
        menu.append(&items.pause).map_err(|_| ())?;
        menu.append(&items.resume).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&items.open_config).map_err(|_| ())?;
        menu.append(&items.open_folder).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&items.exit).map_err(|_| ())?;
        Ok(())
    })();
    if appended.is_err() {
        eprintln!("lwe-gui: cannot build the tray menu");
        return None;
    }

    let (rgba, width, height) = match app_icon() {
        Ok(icon) => icon,
        Err(error) => {
            eprintln!("lwe-gui: {error}");
            return None;
        }
    };
    let icon = match tray_icon::Icon::from_rgba(rgba, width, height) {
        Ok(icon) => icon,
        Err(error) => {
            eprintln!("lwe-gui: cannot create the tray icon image: {error}");
            return None;
        }
    };

    match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("LWEngine")
        .with_icon(icon)
        .build()
    {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("lwe-gui: cannot create the tray icon: {error}");
            None
        }
    }
}

/// Edge of the window/tray icon, in pixels.
const ICON_SIZE: u32 = 64;

/// Bundled LWEngine logo (also shipped as `assets/lwengine.ico` for Windows).
const LOGO_PNG: &[u8] = include_bytes!("../../../assets/lwengine.png");

/// Decode the bundled logo and resize it to a window/tray icon's RGBA pixels.
fn app_icon() -> Result<(Vec<u8>, u32, u32), String> {
    let decoded = ::image::load_from_memory(LOGO_PNG)
        .map_err(|error| format!("cannot decode the bundled logo: {error}"))?;
    let resized = decoded.resize_exact(
        ICON_SIZE,
        ICON_SIZE,
        ::image::imageops::FilterType::Lanczos3,
    );
    let rgba = resized.to_rgba8();
    Ok((rgba.into_raw(), ICON_SIZE, ICON_SIZE))
}

/// Round a dimension to an even number of at least 2 pixels (H.264 needs it).
fn even_dimension(value: u32) -> u32 {
    (value & !1).max(2)
}

/// Scale `size` down (never up) so it fits inside `bound`, keeping aspect.
fn fit_into(size: Vec2, bound: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return bound;
    }
    let scale = (bound.x / size.x).min(bound.y / size.y).min(1.0);
    size * scale
}

/// Shorten a file name for the tile caption.
#[allow(dead_code)]
fn truncate_name(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    let kept: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// One label/value row inside a status `Grid`.
fn stat_row(ui: &mut Ui, palette: Palette, label: &str, value: &str) {
    ui.label(RichText::new(label).size(13.0).color(palette.muted));
    ui.label(RichText::new(value).size(13.0).color(palette.text));
    ui.end_row();
}

fn format_uptime(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {secs}s")
    } else if minutes > 0 {
        format!("{minutes}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

/// File name for notices, falling back to the full path.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Compare two paths, tolerating casing/short-name differences when both
/// still exist on disk.
fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Assignments that explicitly use `path` and therefore must be cleared when
/// the file is deleted. `None` targets the `[default]` section (`--all`).
///
/// Monitor entries that merely inherit `[default]` are skipped: clearing the
/// default entry covers them without touching unrelated per-monitor overrides.
fn assignment_clear_targets(entries: &[AssignmentEntry], path: &Path) -> Vec<Option<String>> {
    let mut targets = Vec::new();
    for entry in entries {
        let Some(spec) = &entry.spec else {
            continue;
        };
        if spec.source() == WallpaperSource::Shader {
            continue;
        }
        if !paths_equal(Path::new(spec.locator()), path) {
            continue;
        }
        let target = if entry.scope == "monitor" {
            match &entry.monitor {
                Some(id) => Some(id.clone()),
                None => continue,
            }
        } else if entry.scope == "default" && entry.monitor.is_none() {
            None
        } else {
            continue;
        };
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// Native window handle of the eframe viewport, used to wake the event loop
/// while the window is hidden in the tray.
#[cfg(windows)]
fn creation_window_hwnd(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match cc.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

#[cfg(not(windows))]
fn creation_window_hwnd(_cc: &eframe::CreationContext<'_>) -> isize {
    0
}

/// Forward tray events into the app and wake the hidden window for each one.
///
/// The global tray handlers run on the UI thread, so we can post the wake
/// message before eframe goes back to waiting for the next frame.
fn install_tray_handlers(hwnd: isize) -> Receiver<TrayEvent> {
    let (sender, receiver) = mpsc::channel();
    let menu_sender = sender.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = menu_sender.send(TrayEvent::Menu(event));
        wake_window(hwnd);
    }));
    let icon_sender = sender;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let _ = icon_sender.send(TrayEvent::Icon(event));
        wake_window(hwnd);
    }));
    receiver
}

/// Keep the hidden window ticking so IPC replies, the hidden status refresh,
/// and tray menu state still run while the settings window is in the tray.
fn spawn_hidden_wake_thread(hwnd: isize, hidden: Arc<AtomicBool>, shutdown: Arc<AtomicBool>) {
    if hwnd == 0 {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("lwe-gui-tray-wake".to_owned())
        .spawn(move || {
            let mut waited = Duration::ZERO;
            while !shutdown.load(Ordering::Relaxed) {
                std::thread::sleep(WAKE_POLL_STEP);
                waited += WAKE_POLL_STEP;
                if waited >= HIDDEN_WAKE_INTERVAL {
                    waited = Duration::ZERO;
                    if hidden.load(Ordering::Relaxed) {
                        wake_window(hwnd);
                    }
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("lwe-gui: cannot start the tray wake thread: {error}");
    }
}

/// Nudge eframe to run another frame while the window is hidden.
///
/// Hidden Win32 windows do not receive the `WM_PAINT` that `request_redraw`
/// asks for, so without this wake tray actions would stay queued until the
/// window is shown again.
fn wake_window(hwnd: isize) {
    #[cfg(windows)]
    if hwnd != 0 {
        let _ = lwe_platform::win32::gui::wake_hidden_window(hwnd);
    }
    #[cfg(not(windows))]
    let _ = hwnd;
}

/// Whether a tray icon event should bring the settings window forward.
fn tray_icon_shows_window(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

/// Tray menu status line and whether Pause/Resume are actionable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrayMenuState {
    status: &'static str,
    can_pause: bool,
    can_resume: bool,
}

fn tray_menu_state(online: bool, paused: bool) -> TrayMenuState {
    if !online {
        TrayMenuState {
            status: "lwed offline",
            can_pause: false,
            can_resume: false,
        }
    } else if paused {
        TrayMenuState {
            status: "Wallpaper paused",
            can_pause: false,
            can_resume: true,
        }
    } else {
        TrayMenuState {
            status: "Wallpaper running",
            can_pause: true,
            can_resume: false,
        }
    }
}

fn choose_config_path(known: Option<PathBuf>, default: Option<PathBuf>) -> Option<PathBuf> {
    known.or(default)
}

/// Build a wallpaper spec from a media file path.
fn spec_for_path(path: &Path) -> Result<WallpaperSpec, String> {
    let kind = MediaKind::of_path(path).ok_or_else(|| {
        format!(
            "{} is not an image or video LWEngine can use",
            path.display()
        )
    })?;
    let source = match kind {
        MediaKind::Image => WallpaperSource::Image,
        MediaKind::Video => WallpaperSource::Video,
        MediaKind::Package => WallpaperSource::Package,
    };
    WallpaperSpec::new(source, path.to_string_lossy()).map_err(|error| error.to_string())
}

/// The spec string shown for a library item, matching what `lwe set` accepts.
fn spec_for_item(item: &MediaItem) -> String {
    let prefix = match item.kind {
        MediaKind::Image => WallpaperSource::Image,
        MediaKind::Video => WallpaperSource::Video,
        MediaKind::Package => WallpaperSource::Package,
    };
    format!("{}:{}", prefix.prefix(), item.path.display())
}

/// Parse a spec string from the UI; rejects typos with a readable message.
fn parse_spec(text: &str) -> Result<WallpaperSpec, String> {
    text.parse::<WallpaperSpec>()
        .map_err(|error: lwe_core::config::ConfigError| error.to_string())
}

/// Where `lwed` lives: next to `lwe-gui`.
fn lwed_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join(if cfg!(windows) { "lwed.exe" } else { "lwed" }))
}

/// Start the daemon in the background without a console window.
fn spawn_daemon() -> Result<(), String> {
    let path = lwed_path().ok_or_else(|| "cannot locate lwed next to lwe-gui".to_owned())?;
    if !path.exists() {
        return Err(format!("lwed was not found at {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new(&path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("cannot start {}: {error}", path.display()))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(&path)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("cannot start {}: {error}", path.display()))
    }
}

/// Open a file or folder in the user's default application.
fn open_path(path: &Path) -> Result<(), String> {
    let spawned = if cfg!(windows) {
        if path.is_dir() {
            std::process::Command::new("explorer.exe").arg(path).spawn()
        } else {
            // `.toml` has no default association on a stock Windows install.
            std::process::Command::new("notepad.exe").arg(path).spawn()
        }
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(path).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(path).spawn()
    };
    spawned
        .map(|_| ())
        .map_err(|error| format!("cannot open {}: {error}", path.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "lwe-gui {}\n\nUsage: lwe-gui [--minimized]\n\n  --minimized  start hidden in the tray\n",
            lwe_core::VERSION
        );
        return;
    }
    let start_minimized = args.iter().any(|arg| arg == "--minimized");

    // Launch the daemon when it is not already answering, like `lwe` expects.
    if !ipc::ping_blocking()
        && let Err(error) = spawn_daemon()
    {
        eprintln!("lwe-gui: {error}");
    }

    let (icon_rgba, icon_width, icon_height) = match app_icon() {
        Ok(icon) => icon,
        Err(error) => {
            eprintln!("lwe-gui: {error}");
            std::process::exit(1);
        }
    };
    let icon = egui::IconData {
        rgba: icon_rgba,
        width: icon_width,
        height: icon_height,
    };
    let options = NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LWEngine")
            .with_inner_size([980.0, 680.0])
            .with_min_inner_size([760.0, 520.0])
            .with_visible(!start_minimized)
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };

    let result = eframe::run_native(
        "LWEngine",
        options,
        Box::new(move |cc| Ok(Box::new(LweApp::new(cc, start_minimized)))),
    );
    if let Err(error) = result {
        eprintln!("lwe-gui: cannot start the window: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_into_keeps_aspect_and_never_upscales() {
        let fitted = fit_into(Vec2::new(256.0, 128.0), Vec2::splat(128.0));
        assert_eq!(fitted, Vec2::new(128.0, 64.0));
        let small = fit_into(Vec2::new(32.0, 32.0), Vec2::splat(128.0));
        assert_eq!(small, Vec2::new(32.0, 32.0));
        let degenerate = fit_into(Vec2::ZERO, Vec2::splat(128.0));
        assert_eq!(degenerate, Vec2::splat(128.0));
    }

    #[test]
    fn spec_for_path_uses_the_right_prefix() {
        let image = spec_for_path(Path::new("C:/w/photo.PNG")).expect("image spec");
        assert_eq!(image.to_string(), "image:C:/w/photo.PNG");
        let video = spec_for_path(Path::new("C:/w/clip.mp4")).expect("video spec");
        assert_eq!(video.to_string(), "video:C:/w/clip.mp4");
        assert!(spec_for_path(Path::new("C:/w/notes.txt")).is_err());
    }

    #[test]
    fn custom_spec_parser_rejects_garbage() {
        assert!(parse_spec("shader:plasma").is_ok());
        assert!(parse_spec("bogus:thing").is_err());
        assert!(parse_spec("").is_err());
    }

    #[test]
    fn truncate_name_shortens_long_names() {
        assert_eq!(truncate_name("short.png", 18), "short.png");
        let long = "a-very-long-wallpaper-file-name.png";
        let truncated = truncate_name(long, 10);
        assert_eq!(truncated.chars().count(), 10);
        assert!(truncated.ends_with('…'));
    }

    fn assignment(monitor: Option<&str>, scope: &str, spec: &str) -> AssignmentEntry {
        AssignmentEntry {
            monitor: monitor.map(str::to_owned),
            scope: scope.to_owned(),
            spec: Some(parse_spec(spec).expect("valid spec")),
            fit: None,
        }
    }

    #[test]
    fn delete_clears_explicit_assignments_for_that_file() {
        let target = Path::new("C:/wallpapers/a.png");
        let entries = vec![
            assignment(None, "default", "image:C:/wallpapers/a.png"),
            assignment(Some("m1"), "monitor", "image:C:/wallpapers/a.png"),
            // Inherits default; clearing default is enough.
            assignment(Some("m2"), "default", "image:C:/wallpapers/a.png"),
            assignment(Some("m3"), "monitor", "image:C:/wallpapers/other.png"),
            assignment(Some("m4"), "monitor", "shader:plasma"),
            AssignmentEntry {
                monitor: Some("m5".to_owned()),
                scope: "none".to_owned(),
                spec: None,
                fit: None,
            },
        ];
        let targets = assignment_clear_targets(&entries, target);
        assert_eq!(targets, vec![None, Some("m1".to_owned())]);
        assert!(assignment_clear_targets(&entries, Path::new("C:/wallpapers/none.png")).is_empty());
    }

    #[test]
    fn app_icon_has_rgba_bytes_for_every_pixel() {
        let (icon, width, height) = app_icon().expect("bundled logo must decode");
        assert_eq!((width, height), (ICON_SIZE, ICON_SIZE));
        assert_eq!(icon.len(), (width * height * 4) as usize);
        let (pixels, rest) = icon.as_chunks::<4>();
        assert!(rest.is_empty());
        // The logo is white lettering on a solid black square.
        assert!(pixels.iter().all(|pixel| pixel[3] == 255));
        assert!(pixels.iter().any(|pixel| pixel[0] == 255));
        assert!(pixels.iter().any(|pixel| pixel[0] == 0));
    }

    fn tray_click(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
        TrayIconEvent::Click {
            id: tray_icon::TrayIconId::new("test"),
            position: tray_icon::dpi::PhysicalPosition::new(0.0, 0.0),
            rect: tray_icon::Rect::default(),
            button,
            button_state,
        }
    }

    #[test]
    fn tray_icon_left_click_or_double_click_shows_window() {
        assert!(tray_icon_shows_window(&tray_click(
            MouseButton::Left,
            MouseButtonState::Up
        )));
        assert!(!tray_icon_shows_window(&tray_click(
            MouseButton::Left,
            MouseButtonState::Down
        )));
        assert!(!tray_icon_shows_window(&tray_click(
            MouseButton::Right,
            MouseButtonState::Up
        )));
        let left_double = TrayIconEvent::DoubleClick {
            id: tray_icon::TrayIconId::new("test"),
            position: tray_icon::dpi::PhysicalPosition::new(0.0, 0.0),
            rect: tray_icon::Rect::default(),
            button: MouseButton::Left,
        };
        assert!(tray_icon_shows_window(&left_double));
        let right_double = TrayIconEvent::DoubleClick {
            id: tray_icon::TrayIconId::new("test"),
            position: tray_icon::dpi::PhysicalPosition::new(0.0, 0.0),
            rect: tray_icon::Rect::default(),
            button: MouseButton::Right,
        };
        assert!(!tray_icon_shows_window(&right_double));
    }

    #[test]
    fn tray_menu_tracks_daemon_state() {
        assert_eq!(
            tray_menu_state(false, false),
            TrayMenuState {
                status: "lwed offline",
                can_pause: false,
                can_resume: false,
            }
        );
        assert_eq!(
            tray_menu_state(true, false),
            TrayMenuState {
                status: "Wallpaper running",
                can_pause: true,
                can_resume: false,
            }
        );
        assert_eq!(
            tray_menu_state(true, true),
            TrayMenuState {
                status: "Wallpaper paused",
                can_pause: false,
                can_resume: true,
            }
        );
    }

    #[test]
    fn tray_config_actions_fall_back_to_the_default_path() {
        let known = PathBuf::from("C:/custom/config.toml");
        let default = PathBuf::from("C:/default/config.toml");
        assert_eq!(
            choose_config_path(Some(known.clone()), Some(default.clone())),
            Some(known)
        );
        assert_eq!(
            choose_config_path(None, Some(default.clone())),
            Some(default)
        );
        assert_eq!(choose_config_path(None, None), None);
    }
}
