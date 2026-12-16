//! `lwe-gui` — native settings window and tray icon for LWEngine.
//!
//! The GUI is a client of the daemon, exactly like `lwe`: every action goes
//! through the IPC commands in `lwe_core::ipc`. It has no renderer and never
//! touches wallpaper state itself, except for editing `config.toml` on the
//! Power & Media tab (followed by `Reload`, so the daemon still validates and
//! applies the change; see `config_edit`).
//!
//! Layout: a tabbed settings window (Library, Monitors, Power & Media, Status)
//! plus a tray icon that can pause/resume, open the config, show the window,
//! and exit. Closing the window hides it to the tray; only Exit quits.
//!
//! FR-5.5 (tray icon), FR-5.6 (GUI settings), FR-5.7 (drag-and-drop and
//! preview thumbnails).

#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

mod config_edit;
mod ipc;
mod library;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::{App, NativeOptions};
use egui::{
    Align, CentralPanel, Color32, Context, Layout, RichText, ScrollArea, TextureHandle,
    TextureOptions, TopBottomPanel, Ui, Vec2,
};
use lwe_core::config::{Fit, HwDecode, WallpaperSource, WallpaperSpec};
use lwe_core::ipc::{AssignmentEntry, Command as IpcCommand, LibraryFolder, Payload};
use lwe_core::monitor::MonitorInfo;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use ipc::{CallKind, IpcClient};
use library::{MediaItem, MediaKind, ScanEvent, ScanHandle};

/// How often the status is polled while the window is visible.
const STATUS_REFRESH: Duration = Duration::from_secs(1);
/// How often the status is polled while hidden in the tray.
const STATUS_REFRESH_HIDDEN: Duration = Duration::from_secs(5);
/// How often monitors and assignments are polled.
const LIST_REFRESH: Duration = Duration::from_secs(3);
/// Edge of a thumbnail tile, in points.
const TILE: f32 = 128.0;
/// A successful notice fades after this long; errors stay until replaced.
const NOTICE_TTL: Duration = Duration::from_secs(6);
/// Thumbnail messages processed per frame, so a large library does not stall
/// the UI while textures are uploaded.
const MAX_THUMBNAILS_PER_FRAME: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    Monitors,
    PowerMedia,
    Status,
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
    ApplyCustomSpec {
        spec: String,
        monitor: Option<String>,
    },
    Clear {
        monitor: Option<String>,
        all: bool,
    },
    SaveSettings,
    Rescan,
    DropPaths(Vec<PathBuf>),
    RequestDelete {
        path: PathBuf,
    },
    ConfirmDelete {
        path: PathBuf,
    },
    CancelDelete,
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

struct TrayMenuIds {
    show: MenuId,
    pause: MenuId,
    resume: MenuId,
    open_config: MenuId,
    open_folder: MenuId,
    exit: MenuId,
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
    custom_spec: String,
    /// Running library scan, if any.
    scan: Option<ScanHandle>,
    items: Vec<MediaItem>,
    thumbnails: HashMap<PathBuf, TextureHandle>,
    scanned_folders: Vec<PathBuf>,
    scan_errors: Vec<String>,
    folder_pick: Option<Receiver<Option<PathBuf>>>,
    /// File waiting for the user to confirm permanent deletion.
    pending_delete: Option<PathBuf>,
    notice: Option<Notice>,
    tray: Option<TrayIcon>,
    tray_menu: TrayMenuIds,
    last_tooltip: String,
    last_status: Instant,
    last_lists: Instant,
    status_in_flight: bool,
    pending_lists: usize,
}

impl LweApp {
    fn new(cc: &eframe::CreationContext<'_>, start_minimized: bool) -> Self {
        // A dark theme suits a wallpaper app and keeps the preview tiles
        // readable regardless of the wallpaper colours.
        cc.egui_ctx.set_visuals(egui::Visuals::dark());

        let client = IpcClient::spawn();
        let (tray, tray_menu) = match build_tray() {
            Some((tray, menu)) => (Some(tray), menu),
            None => (None, TrayMenuIds::placeholder()),
        };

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
            custom_spec: String::new(),
            scan: None,
            items: Vec::new(),
            thumbnails: HashMap::new(),
            scanned_folders: Vec::new(),
            scan_errors: Vec::new(),
            folder_pick: None,
            pending_delete: None,
            notice: None,
            tray,
            tray_menu,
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
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = &event.id;
            if *id == self.tray_menu.show {
                show = true;
            } else if *id == self.tray_menu.pause {
                self.client.send(CallKind::Action, IpcCommand::Pause);
            } else if *id == self.tray_menu.resume {
                self.client.send(CallKind::Action, IpcCommand::Resume);
            } else if *id == self.tray_menu.open_config {
                self.execute(Action::OpenConfig);
            } else if *id == self.tray_menu.open_folder {
                self.execute(Action::OpenConfigFolder);
            } else if *id == self.tray_menu.exit {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show = true;
            }
        }
        if show {
            self.hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    fn handle_close_request(&mut self, ctx: &Context) {
        if ctx.input(|input| input.viewport().close_requested()) && !self.quitting {
            // Closing the window only hides it: the tray icon stays and the
            // wallpaper keeps rendering.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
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
            }
            Err(error) => self.notice_err(format!("cannot read the config: {error}")),
        }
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
                    self.items = items;
                }
                ScanEvent::Thumbnail { path, image } => {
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

    fn execute(&mut self, action: Action) {
        match action {
            Action::Send(kind, command) => self.client.send(kind, command),
            Action::PickFolder => self.pick_folder(),
            Action::StartDaemon => match spawn_daemon() {
                Ok(()) => self.notice_ok("starting lwed"),
                Err(error) => self.notice_err(error),
            },
            Action::OpenConfig => match self.config_path.clone() {
                Some(path) => {
                    if let Err(error) = open_path(&path) {
                        self.notice_err(error);
                    }
                }
                None => self.notice_err("the config path is not known yet"),
            },
            Action::OpenConfigFolder => match self
                .config_path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
            {
                Some(dir) => {
                    if let Err(error) = open_path(&dir) {
                        self.notice_err(error);
                    }
                }
                None => self.notice_err("the config path is not known yet"),
            },
            Action::ApplySelection { monitor } => match self.selection.clone() {
                Some(selection) => match parse_spec(&selection) {
                    Ok(spec) => self.apply_spec(spec, monitor),
                    Err(error) => self.notice_err(error.to_string()),
                },
                None => self.notice_err("select a wallpaper first"),
            },
            Action::ApplyCustomSpec { spec, monitor } => match parse_spec(&spec) {
                Ok(spec) => self.apply_spec(spec, monitor),
                Err(error) => self.notice_err(error.to_string()),
            },
            Action::Clear { monitor, all } => {
                self.client.send(
                    CallKind::Action,
                    IpcCommand::ClearWallpaper { monitor, all },
                );
            }
            Action::SaveSettings => self.save_settings(),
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

    fn ui_top_bar(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("LWEngine");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Library, "Library");
                ui.selectable_value(&mut self.tab, Tab::Monitors, "Monitors");
                ui.selectable_value(&mut self.tab, Tab::PowerMedia, "Power & Media");
                ui.selectable_value(&mut self.tab, Tab::Status, "Status");

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (online_color, tip) = if self.online {
                        (Color32::from_rgb(0x3f, 0xb9, 0x50), "lwed is connected")
                    } else {
                        (Color32::from_rgb(0xd9, 0x3b, 0x3b), "lwed is not running")
                    };
                    ui.label(RichText::new("●").color(online_color))
                        .on_hover_text(tip);
                    ui.separator();
                    if ui.button("Refresh").clicked() {
                        actions.push(Action::Send(CallKind::Status, IpcCommand::Status));
                        actions.push(Action::Send(CallKind::Monitors, IpcCommand::ListMonitors));
                        actions.push(Action::Send(
                            CallKind::Assignments,
                            IpcCommand::GetWallpaper { monitor: None },
                        ));
                        actions.push(Action::Send(CallKind::Library, IpcCommand::LibraryList));
                    }
                    let paused = self.status.as_ref().is_some_and(|status| status.paused);
                    let (label, command) = if paused {
                        ("Resume", IpcCommand::Resume)
                    } else {
                        ("Pause", IpcCommand::Pause)
                    };
                    if ui.button(label).clicked() {
                        actions.push(Action::Send(CallKind::Action, command));
                    }
                });
            });
            ui.add_space(6.0);
        });
    }

    fn ui_bottom_bar(&mut self, ctx: &Context) {
        TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                match &self.notice {
                    Some(notice) => {
                        let color = if notice.ok {
                            Color32::from_rgb(0x3f, 0xb9, 0x50)
                        } else {
                            Color32::from_rgb(0xe0, 0x6c, 0x6c)
                        };
                        ui.label(RichText::new(&notice.text).color(color));
                    }
                    None => {
                        ui.label(RichText::new("Ready").weak());
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(if self.online {
                            "lwed connected"
                        } else {
                            "lwed offline"
                        })
                        .weak(),
                    );
                });
            });
            ui.add_space(3.0);
        });
    }

    fn ui_library(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.heading("Library");
        ui.label("Folders LWEngine scans for wallpapers. Drag a folder onto the window or use Add folder.");

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("Folders");
                if ui.button("Add folder…").clicked() {
                    actions.push(Action::PickFolder);
                }
                if ui.button("Scan").clicked() {
                    actions.push(Action::Rescan);
                }
            });
            match &self.library {
                Some(library) if !library.folders.is_empty() => {
                    for folder in &library.folders {
                        ui.horizontal(|ui| {
                            let status = if folder.exists { "ok" } else { "missing" };
                            let mut line = format!("{}  [{status}]", folder.path);
                            if let Some(files) = folder.files {
                                line.push_str(&format!("  {files} files"));
                            }
                            ui.label(line);
                            if ui.small_button("Remove").clicked() {
                                actions.push(Action::Send(
                                    CallKind::Action,
                                    IpcCommand::LibraryRemove {
                                        path: folder.path.clone(),
                                    },
                                ));
                            }
                        });
                    }
                }
                Some(_) => {
                    ui.label(RichText::new("No library folders yet.").weak());
                }
                None => {
                    ui.label(RichText::new("Waiting for the daemon…").weak());
                }
            }
            if let Some(library) = &self.library {
                if let Some(total) = library.total {
                    ui.label(
                        RichText::new(format!("Daemon counted {total} supported files."))
                            .weak()
                            .small(),
                    );
                }
                for error in &library.errors {
                    ui.colored_label(Color32::from_rgb(0xe0, 0x6c, 0x6c), error);
                }
            }
        });

        let delete_target = self.selected_library_path();
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                match &self.selection {
                    Some(selection) => ui.label(format!("Selected: {selection}")),
                    None => ui.label(RichText::new("Nothing selected — click a tile below").weak()),
                };
                egui::ComboBox::from_id_salt("fit")
                    .selected_text(format!("Fit: {}", self.fit))
                    .show_ui(ui, |ui| {
                        for fit in [Fit::Cover, Fit::Contain, Fit::Stretch, Fit::Center] {
                            ui.selectable_value(&mut self.fit, fit, fit.as_str());
                        }
                    });
                if ui.button("Apply to all monitors").clicked() {
                    actions.push(Action::ApplySelection { monitor: None });
                }
                let target = self.selected_monitor.clone();
                if ui.button("Apply to selected monitor").clicked() {
                    actions.push(Action::ApplySelection { monitor: target });
                }
            });
            ui.horizontal(|ui| {
                let target = self.selected_monitor.clone();
                if ui.button("Clear all wallpapers").clicked() {
                    actions.push(Action::Clear {
                        monitor: None,
                        all: true,
                    });
                }
                if let Some(monitor) = &target
                    && ui
                        .button(format!("Clear {}", self.monitor_label(monitor)))
                        .clicked()
                {
                    actions.push(Action::Clear {
                        monitor: Some(monitor.clone()),
                        all: false,
                    });
                }
                ui.separator();
                let delete_button =
                    ui.add_enabled(delete_target.is_some(), egui::Button::new("Delete file…"));
                if delete_button.clicked()
                    && let Some(path) = &delete_target
                {
                    actions.push(Action::RequestDelete { path: path.clone() });
                }
                if delete_target.is_none() {
                    delete_button.on_hover_text("Select a wallpaper from the grid first");
                }
            });
            ui.horizontal(|ui| {
                ui.label("Custom spec:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_spec)
                        .desired_width(280.0)
                        .hint_text("shader:plasma or image:C:\\path.png"),
                );
                if ui.button("Apply").clicked() && !self.custom_spec.trim().is_empty() {
                    let target = self.selected_monitor.clone();
                    actions.push(Action::ApplyCustomSpec {
                        spec: self.custom_spec.trim().to_owned(),
                        monitor: target,
                    });
                }
            });
        });

        ui.add_space(8.0);
        if self.scan.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Scanning library…");
            });
        }
        for error in &self.scan_errors {
            ui.colored_label(Color32::from_rgb(0xe0, 0x6c, 0x6c), error);
        }
        if self.items.is_empty() {
            if self.scan.is_none() {
                ui.label(RichText::new("No wallpapers in the library folders.").weak());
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
                        let cell = Vec2::new(TILE + 20.0, TILE + 40.0);
                        ui.allocate_ui_with_layout(cell, Layout::top_down(Align::Center), |ui| {
                            let border = if selected {
                                egui::Stroke::new(2.0_f32, Color32::from_rgb(0x4f, 0x9c, 0xf5))
                            } else {
                                egui::Stroke::NONE
                            };
                            let response = egui::Frame::group(ui.style())
                                .stroke(border)
                                .show(ui, |ui| {
                                    ui.set_min_size(Vec2::splat(TILE));
                                    ui.set_max_size(Vec2::splat(TILE));
                                    ui.allocate_ui_with_layout(
                                        Vec2::splat(TILE),
                                        Layout::centered_and_justified(egui::Direction::TopDown),
                                        |ui| {
                                            if let Some(texture) = self.thumbnails.get(&item.path) {
                                                let size = fit_into(
                                                    texture.size_vec2(),
                                                    Vec2::splat(TILE),
                                                );
                                                ui.add(
                                                    egui::Image::new(
                                                        egui::load::SizedTexture::new(
                                                            texture.id(),
                                                            size,
                                                        ),
                                                    )
                                                    .fit_to_exact_size(size),
                                                );
                                            } else {
                                                let (rect, _) = ui.allocate_exact_size(
                                                    Vec2::splat(TILE),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    rect,
                                                    4.0,
                                                    Color32::from_gray(38),
                                                );
                                                ui.painter().text(
                                                    rect.center(),
                                                    egui::Align2::CENTER_CENTER,
                                                    item.kind.label(),
                                                    egui::FontId::proportional(14.0),
                                                    Color32::from_gray(170),
                                                );
                                            }
                                        },
                                    );
                                })
                                .response
                                .interact(egui::Sense::click());
                            if response.clicked() {
                                self.selection = Some(spec.clone());
                            }
                            response.on_hover_text(item.path.display().to_string());
                            let label = truncate_name(&item.name, 18);
                            ui.label(RichText::new(label).small().color(if selected {
                                Color32::from_rgb(0x9c, 0xc7, 0xff)
                            } else {
                                ui.visuals().text_color()
                            }));
                        });
                    }
                });
            });
    }

    fn ui_monitors(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.heading("Monitors");
        ui.label("Assign a selected wallpaper per monitor, or clear a monitor's assignment.");
        ui.add_space(6.0);

        let target_choice = egui::ComboBox::from_id_salt("assign_target")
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
        ui.label(
            RichText::new("Drag-and-drop and 'Apply to selected monitor' use this target.")
                .weak()
                .small(),
        );
        ui.separator();

        if self.monitors.is_empty() {
            ui.label(RichText::new("No monitors reported yet. Is lwed running?").weak());
            if ui.button("Refresh").clicked() {
                actions.push(Action::Send(CallKind::Monitors, IpcCommand::ListMonitors));
            }
            return;
        }

        for monitor in &self.monitors {
            let id = monitor.id.as_str().to_owned();
            let entry = self
                .assignments
                .iter()
                .find(|entry| entry.monitor.as_deref() == Some(id.as_str()));
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.strong(&monitor.name);
                    ui.label(RichText::new(&id).weak().small());
                });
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
                ui.label(details);

                match entry.and_then(|entry| entry.spec.as_ref().map(|spec| (entry, spec))) {
                    Some((entry, spec)) => {
                        let fit = entry.fit.map(|fit| format!(" ({fit})")).unwrap_or_default();
                        ui.label(format!("Wallpaper: {spec}{fit} [{}]", entry.scope));
                    }
                    None => {
                        ui.label(RichText::new("Wallpaper: none").weak());
                    }
                }

                ui.horizontal(|ui| {
                    if ui.button("Assign selected").clicked() {
                        actions.push(Action::ApplySelection {
                            monitor: Some(id.clone()),
                        });
                    }
                    if ui.button("Clear").clicked() {
                        actions.push(Action::Clear {
                            monitor: Some(id.clone()),
                            all: false,
                        });
                    }
                });
            });
        }

        if let Some(default_entry) = self
            .assignments
            .iter()
            .find(|entry| entry.monitor.is_none())
        {
            ui.separator();
            ui.label(RichText::new("Default assignment ([default])").strong());
            match &default_entry.spec {
                Some(spec) => {
                    let fit = default_entry
                        .fit
                        .map(|fit| format!(" ({fit})"))
                        .unwrap_or_default();
                    ui.label(format!("{spec}{fit}"));
                }
                None => {
                    ui.label(RichText::new("none").weak());
                }
            }
        }
    }

    fn ui_power_media(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.heading("Power & Media");
        ui.label("Edits [general] and [media] in config.toml. Saving reloads the daemon.");
        ui.add_space(8.0);

        if self.settings.is_none() {
            ui.label(RichText::new("Loading config…").weak());
            return;
        }

        let Some(state) = self.settings.as_mut() else {
            return;
        };
        let current = &mut state.current;
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.strong("Power rules");
            ui.checkbox(
                &mut current.pause_on_fullscreen,
                "Pause while a fullscreen app is active",
            );
            ui.horizontal(|ui| {
                ui.label("Pause on battery below:");
                ui.add(
                    egui::DragValue::new(&mut current.pause_on_battery_below)
                        .range(0..=100u8)
                        .suffix(" %"),
                );
            });
            ui.label(RichText::new("0 disables the battery rule.").weak().small());
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.strong("Media");
            ui.horizontal(|ui| {
                ui.label("Max video height:");
                ui.add(
                    egui::DragValue::new(&mut current.max_height)
                        .range(0..=lwe_core::config::MAX_MEDIA_HEIGHT)
                        .speed(10)
                        .suffix(" px"),
                );
            });
            ui.label(
                RichText::new("0 follows the monitor height (FR-2.9).")
                    .weak()
                    .small(),
            );
            ui.horizontal(|ui| {
                ui.label("Hardware decode:");
                egui::ComboBox::from_id_salt("hw_decode")
                    .selected_text(current.hw_decode.as_str())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut current.hw_decode, HwDecode::Auto, "auto");
                        ui.selectable_value(&mut current.hw_decode, HwDecode::Off, "off");
                    });
            });
        });

        let dirty = state.current != state.original;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(dirty, egui::Button::new("Save & Reload"))
                .clicked()
            {
                actions.push(Action::SaveSettings);
            }
            if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                state.current = state.original.clone();
            }
            if ui.button("Open config file").clicked() {
                actions.push(Action::OpenConfig);
            }
            if ui.button("Open config folder").clicked() {
                actions.push(Action::OpenConfigFolder);
            }
        });
        if dirty {
            ui.label(
                RichText::new("Unsaved changes — not applied until you save.")
                    .color(Color32::from_rgb(0xdc, 0xb6, 0x4b))
                    .small(),
            );
        } else {
            ui.label(RichText::new("No unsaved changes.").weak().small());
        }
        if let Some(path) = &self.config_path {
            ui.label(
                RichText::new(format!("Config: {}", path.display()))
                    .weak()
                    .small(),
            );
        }
    }

    fn ui_status(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.heading("Status");
        ui.add_space(4.0);
        if !self.online {
            ui.colored_label(
                Color32::from_rgb(0xe0, 0x6c, 0x6c),
                "lwed is not running or not reachable.",
            );
            ui.horizontal(|ui| {
                if ui.button("Start lwed").clicked() {
                    actions.push(Action::StartDaemon);
                }
                if ui.button("Retry").clicked() {
                    actions.push(Action::Send(CallKind::Status, IpcCommand::Status));
                }
            });
            return;
        }

        let Some(status) = &self.status else {
            ui.label("Waiting for status…");
            return;
        };

        egui::Grid::new("status_grid")
            .num_columns(2)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                ui.strong("Version");
                ui.label(format!("{} (protocol {})", status.version, status.protocol));
                ui.end_row();

                ui.strong("Backend");
                ui.label(&status.backend);
                ui.end_row();

                ui.strong("Adapter");
                ui.label(status.adapter.as_deref().unwrap_or("unknown"));
                ui.end_row();

                ui.strong("State");
                ui.label(if status.paused { "paused" } else { "rendering" });
                ui.end_row();

                ui.strong("Uptime");
                ui.label(format_uptime(status.uptime_secs));
                ui.end_row();

                ui.strong("Monitors");
                ui.label(status.monitors.to_string());
                ui.end_row();

                ui.strong("Wallpapers");
                ui.label(format!(
                    "{} assigned, {} rendering",
                    status.assignments, status.attached
                ));
                ui.end_row();

                ui.strong("Frame drops");
                ui.label(status.frame_drops.to_string());
                ui.end_row();

                ui.strong("GPU frame");
                ui.label(match status.gpu_frame_ms {
                    Some(ms) => format!(
                        "{ms:.2} ms average, {:.2} ms worst",
                        status.gpu_frame_max_ms.unwrap_or(ms)
                    ),
                    None => "unavailable (no GPU content or no timestamps)".to_owned(),
                });
                ui.end_row();

                ui.strong("Startup");
                ui.label(match status.startup_ms {
                    Some(ms) => format!("{ms:.0} ms to first frame"),
                    None => "no wallpaper shown yet".to_owned(),
                });
                ui.end_row();

                ui.strong("Config");
                ui.label(&status.config_path);
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if status.paused {
                if ui.button("Resume").clicked() {
                    actions.push(Action::Send(CallKind::Action, IpcCommand::Resume));
                }
            } else if ui.button("Pause").clicked() {
                actions.push(Action::Send(CallKind::Action, IpcCommand::Pause));
            }
            if ui.button("Reload config").clicked() {
                actions.push(Action::Send(CallKind::Action, IpcCommand::Reload));
            }
            if ui.button("Refresh").clicked() {
                actions.push(Action::Send(CallKind::Status, IpcCommand::Status));
            }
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
        let Some(path) = self.pending_delete.clone() else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::new("delete_file_modal")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.heading("Delete wallpaper file?");
            ui.add_space(6.0);
            ui.label(RichText::new(path.display().to_string()).monospace());
            ui.add_space(6.0);
            ui.label("This permanently deletes the file from disk and cannot be undone.");
            ui.label(
                RichText::new("Assignments pointing to this file will be cleared.")
                    .weak()
                    .small(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let delete = ui.add(
                    egui::Button::new(RichText::new("Delete file").color(Color32::WHITE))
                        .fill(Color32::from_rgb(0xb0, 0x2a, 0x2a)),
                );
                if delete.clicked() {
                    actions.push(Action::ConfirmDelete { path: path.clone() });
                }
                if ui.button("Cancel").clicked() {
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
        self.handle_close_request(ctx);
        self.refresh_if_due();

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
            self.ui_top_bar(ctx, &mut actions);
            self.ui_bottom_bar(ctx);
            CentralPanel::default().show(ctx, |ui| match self.tab {
                Tab::Library => self.ui_library(ui, &mut actions),
                Tab::Monitors => self.ui_monitors(ui, &mut actions),
                Tab::PowerMedia => self.ui_power_media(ui, &mut actions),
                Tab::Status => self.ui_status(ui, &mut actions),
            });
            self.ui_delete_modal(ctx, &mut actions);
        }

        for action in actions {
            self.execute(action);
        }

        ctx.request_repaint_after(Duration::from_millis(200));
    }
}

impl TrayMenuIds {
    fn placeholder() -> Self {
        Self {
            show: MenuId::new("lwe-show"),
            pause: MenuId::new("lwe-pause"),
            resume: MenuId::new("lwe-resume"),
            open_config: MenuId::new("lwe-open-config"),
            open_folder: MenuId::new("lwe-open-folder"),
            exit: MenuId::new("lwe-exit"),
        }
    }
}

/// Build the tray icon and menu. Returns `None` when the platform refuses a
/// tray icon (the settings window still works).
fn build_tray() -> Option<(TrayIcon, TrayMenuIds)> {
    let menu = Menu::new();
    let show = MenuItem::new("Show window", true, None);
    let pause = MenuItem::new("Pause", true, None);
    let resume = MenuItem::new("Resume", true, None);
    let open_config = MenuItem::new("Open config", true, None);
    let open_folder = MenuItem::new("Open config folder", true, None);
    let exit = MenuItem::new("Exit", true, None);

    let ids = TrayMenuIds {
        show: show.id().clone(),
        pause: pause.id().clone(),
        resume: resume.id().clone(),
        open_config: open_config.id().clone(),
        open_folder: open_folder.id().clone(),
        exit: exit.id().clone(),
    };

    let appended = (|| -> Result<(), ()> {
        menu.append(&show).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&pause).map_err(|_| ())?;
        menu.append(&resume).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&open_config).map_err(|_| ())?;
        menu.append(&open_folder).map_err(|_| ())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|_| ())?;
        menu.append(&exit).map_err(|_| ())?;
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
        .with_tooltip("LWEngine")
        .with_icon(icon)
        .build()
    {
        Ok(tray) => Some((tray, ids)),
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

/// Scale `size` down (never up) so it fits inside `bound`, keeping aspect.
fn fit_into(size: Vec2, bound: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return bound;
    }
    let scale = (bound.x / size.x).min(bound.y / size.y).min(1.0);
    size * scale
}

/// Shorten a file name for the tile caption.
fn truncate_name(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    let kept: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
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
    };
    WallpaperSpec::new(source, path.to_string_lossy()).map_err(|error| error.to_string())
}

/// The spec string shown for a library item, matching what `lwe set` accepts.
fn spec_for_item(item: &MediaItem) -> String {
    let prefix = match item.kind {
        MediaKind::Image => WallpaperSource::Image,
        MediaKind::Video => WallpaperSource::Video,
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
            env!("CARGO_PKG_VERSION")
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
}
