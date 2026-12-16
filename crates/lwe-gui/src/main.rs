//! `lwe-gui` — GUI application for LWEngine wallpaper engine.
//! Uses eframe/egui for native Rust GUI.

use eframe::{App, NativeOptions};
use egui::{CentralPanel, Context, TextureHandle, TopBottomPanel, Window};
use lwe_core::config::{WallpaperSource, WallpaperSpec};
use lwe_core::ipc::transport;
use lwe_core::ipc::{Command as IpcCommand, Payload, Request};
use lwe_core::monitor::MonitorInfo;
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::mpsc::{self, Receiver, Sender};
use tray_icon::{
    TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuItem, PredefinedMenuItem},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppTab {
    Library,
    Monitors,
    PowerMedia,
    Status,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum IpcRequest {
    Ping,
    Status,
    ListMonitors,
    Pause,
    Resume,
    Reload,
    LibraryList,
    SetWallpaperFromPath { path: String },
}

#[derive(Debug, Clone)]
enum IpcResponse {
    Status { payload: Payload },
    Error(String),
    Done,
}

struct GUIDaemon {
    #[allow(dead_code)]
    config_path: String,
    tab: AppTab,
    #[allow(dead_code)]
    tray_icon: TrayIcon,
    // IPC state
    daemon_status: Option<Payload>,
    monitors: Vec<MonitorInfo>,
    ipc_tx: Sender<IpcRequest>,
    ipc_rx: Receiver<IpcResponse>,
    pending_request: Option<IpcRequest>,
    // Drag-and-drop state
    dropped_files: Vec<String>,
    // Thumbnail cache: path -> texture handle
    #[allow(dead_code)]
    thumbnails: BTreeMap<String, TextureHandle>,
    // Whether to show thumbnails
    #[allow(dead_code)]
    show_thumbnails: bool,
}

impl Default for GUIDaemon {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let (resp_tx, resp_rx) = mpsc::channel();

        // Spawn IPC worker thread
        std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            rt.block_on(async move {
                while let Ok(req) = rx.recv() {
                    let response = match req {
                        IpcRequest::Ping => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::Ping,
                            })
                            .await
                            {
                                Ok(r) if r.ok => IpcResponse::Done,
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::Status => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::Status,
                            })
                            .await
                            {
                                Ok(r) if r.ok => {
                                    if let Some(payload) = r.payload {
                                        IpcResponse::Status { payload }
                                    } else {
                                        IpcResponse::Error("empty response".to_owned())
                                    }
                                }
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::ListMonitors => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::ListMonitors,
                            })
                            .await
                            {
                                Ok(r) if r.ok => {
                                    if let Some(Payload::Monitors { monitors }) = r.payload {
                                        IpcResponse::Status {
                                            payload: Payload::Monitors { monitors },
                                        }
                                    } else {
                                        IpcResponse::Error("unexpected response".to_owned())
                                    }
                                }
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::Pause => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::Pause,
                            })
                            .await
                            {
                                Ok(r) if r.ok => IpcResponse::Done,
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::Resume => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::Resume,
                            })
                            .await
                            {
                                Ok(r) if r.ok => IpcResponse::Done,
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::Reload => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::Reload,
                            })
                            .await
                            {
                                Ok(r) if r.ok => IpcResponse::Done,
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::LibraryList => {
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::LibraryList,
                            })
                            .await
                            {
                                Ok(r) if r.ok => {
                                    if let Some(payload) = r.payload {
                                        IpcResponse::Status { payload }
                                    } else {
                                        IpcResponse::Error("empty response".to_owned())
                                    }
                                }
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                        IpcRequest::SetWallpaperFromPath { path } => {
                            // Parse path into WallpaperSpec (e.g., image:path or video:path)
                            let spec: WallpaperSpec = WallpaperSpec::from_str(&path)
                                .unwrap_or_else(|_| {
                                    WallpaperSpec::new(WallpaperSource::Image, &path).unwrap()
                                });
                            // Use the existing SetWallpaper command with spec field
                            match transport::call(&Request {
                                id: 1,
                                command: IpcCommand::SetWallpaper {
                                    spec,
                                    all: false,
                                    monitor: None,
                                    fit: None,
                                },
                            })
                            .await
                            {
                                Ok(r) if r.ok => IpcResponse::Done,
                                Ok(r) => IpcResponse::Error(
                                    r.error.unwrap_or_else(|| "daemon error".to_owned()),
                                ),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            }
                        }
                    };
                    let _ = resp_tx.send(response);
                }
            });
        });

        let menu = Menu::new();

        // Add predefined separator
        menu.append(&PredefinedMenuItem::separator())
            .expect("failed to append separator");

        // Pause item
        let pause_item = MenuItem::new("Pause", true, None);
        menu.append(&pause_item).expect("failed to append pause");

        // Predefined separator
        menu.append(&PredefinedMenuItem::separator())
            .expect("failed to append separator");

        // Resume item
        let resume_item = MenuItem::new("Resume", true, None);
        menu.append(&resume_item).expect("failed to append resume");

        // Predefined separator
        menu.append(&PredefinedMenuItem::separator())
            .expect("failed to append separator");

        // Open Config
        let open_config_item = MenuItem::new("Open Config", true, None);
        menu.append(&open_config_item)
            .expect("failed to append open config");

        // Open Config Folder
        let open_config_folder_item = MenuItem::new("Open Config Folder", true, None);
        menu.append(&open_config_folder_item)
            .expect("failed to append open config folder");

        // Predefined separator
        menu.append(&PredefinedMenuItem::separator())
            .expect("failed to append separator");

        // Exit
        let exit_item = MenuItem::new("Exit", true, None);
        menu.append(&exit_item).expect("failed to append exit");

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("LWEngine")
            .build()
            .expect("failed to create tray icon");

        Self {
            config_path: "config.toml".to_owned(),
            tab: AppTab::Library,
            tray_icon,
            daemon_status: None,
            monitors: Vec::new(),
            ipc_tx: tx,
            ipc_rx: resp_rx,
            pending_request: None,
            dropped_files: Vec::new(),
            thumbnails: BTreeMap::new(),
            show_thumbnails: true,
        }
    }
}

impl App for GUIDaemon {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // Process any IPC responses
        while let Ok(response) = self.ipc_rx.try_recv() {
            match response {
                IpcResponse::Status { payload } => {
                    if let Payload::Monitors { monitors } = &payload {
                        self.monitors = monitors.clone();
                    } else {
                        self.daemon_status = Some(payload);
                    }
                }
                IpcResponse::Error(e) => {
                    log::warn!("IPC error: {}", e);
                }
                IpcResponse::Done => {
                    // Request completed successfully
                }
            }
            self.pending_request = None;
        }

        // Handle drag-and-drop files from egui raw input
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.as_ref())
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        });
        if !dropped.is_empty() {
            // Send each dropped file to daemon via IPC
            for path in &dropped {
                // Use SetWallpaperFromPath IPC command
                self.ipc_tx
                    .send(IpcRequest::SetWallpaperFromPath { path: path.clone() })
                    .ok();
                // Also add to recent list for display
                self.dropped_files.push(path.clone());
            }
        }
        if !dropped.is_empty() {
            ctx.input(|_| {}); // consume event to reset drop state
        }

        // Top bar with tabs
        TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Library").clicked() {
                    self.tab = AppTab::Library;
                }
                if ui.button("Monitors").clicked() {
                    self.tab = AppTab::Monitors;
                    self.ipc_tx.send(IpcRequest::ListMonitors).ok();
                }
                if ui.button("Power & Media").clicked() {
                    self.tab = AppTab::PowerMedia;
                }
                if ui.button("Status").clicked() {
                    self.tab = AppTab::Status;
                    self.ipc_tx.send(IpcRequest::Status).ok();
                }
                if ui.button("Exit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });

        // Side panel
        egui::SidePanel::left("side_panel").show(ctx, |ui| {
            ui.label("LWEngine GUI");
            ui.separator();
            if ui.button("Refresh Status").clicked() {
                self.ipc_tx.send(IpcRequest::Status).ok();
            }
            if ui.button("Pause").clicked() {
                self.ipc_tx.send(IpcRequest::Pause).ok();
            }
            if ui.button("Resume").clicked() {
                self.ipc_tx.send(IpcRequest::Resume).ok();
            }
            if ui.button("Start Minimized").clicked() {
                self.ipc_tx.send(IpcRequest::Status).ok();
                // TODO: implement start_minimized toggle later
            }
            if ui.button("Reload").clicked() {
                self.ipc_tx.send(IpcRequest::Reload).ok();
            }
        });

        // Main content area
        CentralPanel::default().show(ctx, |_ui| {
            Window::new("Content").show(ctx, |ui| {
                // Drag-and-drop instruction area
                ui.horizontal(|ui| {
                    ui.label("Drag & drop images or videos here:");
                    ui.label("(PNG, JPEG, WebP)");
                });
                ui.separator();
                ui.heading("Recent drops");
                for path in &self.dropped_files {
                    ui.label(path);
                }
                // Button to manually add folder
                if ui.button("Add Library Folder").clicked() {
                    // TODO: Open folder dialog with native picker
                    // For now, just show instruction
                    ui.label("Feature: Open folder dialog (coming soon)");
                }
            });
        });

        // Request status on startup if not loaded
        if self.daemon_status.is_none() && self.pending_request.is_none() {
            self.ipc_tx.send(IpcRequest::Status).ok();
            self.pending_request = Some(IpcRequest::Status);
        }
    }
}

#[allow(dead_code)]
impl GUIDaemon {
    fn ui_library(&mut self, ui: &mut egui::Ui) {
        ui.heading("Library");
        ui.label("Add folders containing wallpaper images and videos.");
        ui.label(format!("Config: {}", self.config_path));
        if ui.button("Scan Library Folders").clicked() {
            // Send scan request to daemon
            self.ipc_tx.send(IpcRequest::LibraryList).ok();
        }
        ui.label("Monitors with wallpaper will appear here after scan.");
    }

    fn ui_monitors(&mut self, ui: &mut egui::Ui) {
        ui.heading("Monitors");
        ui.label("Per-monitor wallpaper assignment");
        if self.monitors.is_empty() {
            ui.label("No monitors loaded. Click 'Monitors' tab to load.");
        } else {
            for monitor in &self.monitors {
                ui.label(format!(
                    "{}: {}x{}",
                    monitor.name, monitor.size_px.0, monitor.size_px.1
                ));
            }
        }
    }

    fn ui_power_media(&mut self, ui: &mut egui::Ui) {
        ui.heading("Power & Media");
        ui.label("Power rules and media settings");
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        ui.heading("Status");
        if let Some(Payload::Status {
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
        }) = &self.daemon_status
        {
            ui.label(format!("Version: {} (protocol {})", version, protocol));
            ui.label(format!("Backend: {}", backend));
            ui.label(format!("Uptime: {}s", uptime_secs));
            ui.label(format!("Monitors: {}", monitors));
            ui.label(format!(
                "Assignments: {} assigned, {} rendering",
                assignments, attached
            ));
            ui.label(format!("Frame drops: {}", frame_drops));
            ui.label(format!("Paused: {}", paused));
            if let Some(ms) = gpu_frame_ms {
                ui.label(format!(
                    "GPU frame: {:.2}ms avg, {:.2}ms max",
                    ms,
                    gpu_frame_max_ms.unwrap_or(*ms)
                ));
            }
            if let Some(ms) = startup_ms {
                ui.label(format!("Startup: {:.0}ms to first frame", ms));
            }
            if let Some(adapter) = adapter {
                ui.label(format!("Adapter: {}", adapter));
            }
            ui.label(format!("Config: {}", config_path));
        } else {
            ui.label("Not connected to daemon. Start lwed first.");
        }
    }
}

/// Path to `lwed.exe` next to the running `lwe-gui.exe`.
fn lwed_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join(if cfg!(windows) { "lwed.exe" } else { "lwed" }))
}

/// Start the daemon in the background if it is not already running.
fn ensure_daemon_running() {
    // Try to ping the daemon first
    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    let already_running = {
        let result = transport::call(&Request {
            id: 1,
            command: IpcCommand::Ping,
        });
        rt.block_on(async { matches!(result.await, Ok(r) if r.ok) })
    };

    if already_running {
        return;
    }

    // Try to start the daemon
    let daemon_path = match lwed_path() {
        Some(p) => p,
        None => {
            log::warn!("could not resolve lwed path");
            return;
        }
    };

    if !daemon_path.exists() {
        log::warn!("lwed not found at {:?}", daemon_path);
        return;
    }

    // Spawn daemon in the background without a terminal window
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = std::process::Command::new(&daemon_path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new(&daemon_path).spawn();
    }

    // Wait briefly for daemon to start
    std::thread::sleep(std::time::Duration::from_millis(500));
}

fn main() {
    // Start daemon if not already running
    ensure_daemon_running();

    let native_options = NativeOptions::default();

    eframe::run_native(
        "LWEngine GUI",
        native_options,
        Box::new(|_cc| Ok(Box::new(GUIDaemon::default()))),
    )
    .expect("failed to start eframe GUI");
}
