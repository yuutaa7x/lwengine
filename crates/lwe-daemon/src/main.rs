//! `lwed` — LWEngine background daemon.
//!
//! Threads:
//!
//! * the tokio runtime runs the IPC control plane and config edits;
//! * a loader thread decodes wallpapers;
//! * a library thread watches the configured folders and refreshes the
//!   cached media index;
//! * a render thread owns the platform backend and the GPU renderer.
//!
//! The daemon never blocks the render thread on IPC, decode, or disk I/O
//! (INV-5), and exits within one frame of a shutdown request (INV-6/INV-11).

mod probe;
mod render;

use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Context as _;
use clap::Parser;
use lwe_core::config::{Config, ConfigError, WallpaperSource};
use lwe_core::ipc::{self, AssignmentEntry, Command, LibraryFolder, Payload, Request, Response};
use lwe_core::monitor::MonitorId;
use lwe_core::paths::ProjectPaths;
use lwe_core::resolve::resolve_locator;
use lwe_core::supervisor::RestartPolicy;
use lwe_core::{VERSION, logging};
use lwe_media::library::{self, LibraryEvent, LibraryWatcher};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, error, info, warn};

use crate::render::{Command as RenderCommand, LoadJob, Snapshot};

#[derive(Debug, Parser)]
#[command(name = "lwed", version = VERSION, about = "LWEngine background daemon")]
struct Args {
    /// Path to config.toml (defaults to the per-user config directory).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Verbose logging (overridden by RUST_LOG).
    #[arg(long, short)]
    verbose: bool,

    /// Print detected monitors and exit (no IPC listener).
    #[arg(long)]
    once: bool,

    /// Developer probe: run one attach cycle and print the working set at each
    /// step, then exit without starting the daemon (NFR-4). Runs before the
    /// tokio runtime and logging exist, so it can isolate their cost.
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        default_missing_value = "main",
        value_parser = ["main", "thread", "window", "small", "logged"]
    )]
    probe_attach: Option<String>,
}

struct AppState {
    started: Instant,
    config_path: PathBuf,
    cache_dir: PathBuf,
    snapshot: Arc<Mutex<Snapshot>>,
    commands: std_mpsc::Sender<RenderCommand>,
    watch: std_mpsc::Sender<WatchControl>,
}

/// Folder-list updates for the library bridge thread (FR-1.3).
#[derive(Debug)]
enum WatchControl {
    /// Replace the watched folders, restart the watcher, rebuild the index.
    SetFolders(Vec<PathBuf>),
    /// Exit the bridge thread and stop the watcher (clean shutdown, INV-11).
    Stop,
}

fn main() {
    // Process start, before argument parsing or the runtime, so the
    // start-to-first-frame measurement (NFR-5) covers everything.
    let boot = Instant::now();
    let args = Args::parse();

    if let Some(mode) = args.probe_attach.as_deref() {
        let mode = match probe::Mode::parse(mode) {
            Some(mode) => mode,
            None => {
                eprintln!("lwed: unknown probe mode {mode:?}");
                std::process::exit(2);
            }
        };
        let result = if mode == probe::Mode::Logged {
            // Same as `main`, but with the daemon's logging stack initialized.
            let paths = match ProjectPaths::resolve() {
                Ok(paths) => paths,
                Err(error) => {
                    eprintln!("lwed: {error:#}");
                    std::process::exit(1);
                }
            };
            let _guard = logging::init(args.verbose, &paths.log_dir()).ok();
            probe::run(probe::Mode::Main)
        } else {
            probe::run(mode)
        };
        if let Err(error) = result {
            eprintln!("lwed: {error:#}");
            std::process::exit(1);
        }
        return;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("lwed: building the tokio runtime: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = runtime.block_on(run(args, boot)) {
        eprintln!("lwed: {error:#}");
        std::process::exit(1);
    }
}

async fn run(args: Args, boot: Instant) -> anyhow::Result<()> {
    let paths = ProjectPaths::resolve().context("resolving per-user directories")?;
    let config_path = args.config.unwrap_or_else(|| paths.config_file());

    let _log_guard =
        logging::init(args.verbose, &paths.log_dir()).context("initializing logging")?;
    logging::install_panic_hook();

    info!(
        version = VERSION,
        endpoint = %ipc::transport::endpoint_description(),
        config = %config_path.display(),
        "starting lwed"
    );

    let config = match Config::load(&config_path) {
        Ok(config) => config,
        Err(ConfigError::Read { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            warn!(path = %config_path.display(), "config not found; using defaults");
            Config::default()
        }
        Err(error) => return Err(error).context("loading config"),
    };

    if args.once {
        let backend = lwe_platform::detect().context("selecting a display backend")?;
        let monitors = backend.monitors().context("enumerating monitors")?;
        for monitor in &monitors {
            info!(
                id = %monitor.id,
                name = %monitor.name,
                width = monitor.size_px.0,
                height = monitor.size_px.1,
                scale = monitor.scale,
                "monitor detected"
            );
        }
        info!(
            backend = backend.name(),
            monitors = monitors.len(),
            capabilities = ?backend.capabilities(),
            "--once requested; exiting"
        );
        return Ok(());
    }

    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let initial_folders = config.general.library.clone();

    let (command_tx, command_rx) = std_mpsc::channel::<RenderCommand>();
    let commands = Arc::new(Mutex::new(command_rx));
    let (load_tx, load_rx) = std_mpsc::channel::<LoadJob>();
    let waker = render::Waker::default();
    render::spawn_loader(load_rx, command_tx.clone(), waker.clone());

    // FR-6.5: supervise the render thread. A crash is restarted with
    // exponential backoff (max 5x/minute); after that, fall back to a static
    // wallpaper instead of restarting forever.
    let (render_done_tx, mut render_done_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let mut render_handle = Some(spawn_render_thread(
        config,
        config_path.clone(),
        Arc::clone(&commands),
        load_tx.clone(),
        Arc::clone(&snapshot),
        boot,
        waker.clone(),
        render_done_tx.clone(),
    )?);
    let mut restart_policy = RestartPolicy::default();
    let mut render_started = Instant::now();

    let (watch_tx, watch_handle) = spawn_library_watch(paths.cache_dir().clone(), initial_folders)
        .context("spawning the library watcher thread")?;

    let state = Arc::new(AppState {
        started: Instant::now(),
        config_path: config_path.clone(),
        cache_dir: paths.cache_dir().clone(),
        snapshot: Arc::clone(&snapshot),
        commands: command_tx.clone(),
        watch: watch_tx,
    });

    let mut listener = ipc::transport::bind().context("binding the IPC listener")?;
    info!("ipc listener ready");

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("shutdown signal received");
                break;
            }
            exited = render_done_rx.recv(), if render_handle.is_some() => {
                let message = exited.unwrap_or_else(|| "renderer stopped".to_owned());
                if let Some(handle) = render_handle.take() {
                    let _ = handle.join();
                }
                if render_started.elapsed() >= std::time::Duration::from_secs(60) {
                    restart_policy.record_success();
                }
                error!(%message, "renderer exited unexpectedly");
                match restart_policy.record_failure(Instant::now()) {
                    Some(delay) => {
                        warn!(
                            delay_ms = delay.as_millis() as u64,
                            failures = restart_policy.failures_in_window(),
                            "restarting the renderer after backoff"
                        );
                        if let Ok(mut state) = snapshot.lock() {
                            state.renderer_error = Some(message);
                        }
                        tokio::time::sleep(delay).await;
                        let next_config = Config::load_or_default(&config_path).unwrap_or_default();
                        match spawn_render_thread(
                            next_config,
                            config_path.clone(),
                            Arc::clone(&commands),
                            load_tx.clone(),
                            Arc::clone(&snapshot),
                            Instant::now(),
                            waker.clone(),
                            render_done_tx.clone(),
                        ) {
                            Ok(handle) => {
                                render_handle = Some(handle);
                                render_started = Instant::now();
                            }
                            Err(error) => {
                                error!(%error, "could not respawn the renderer");
                                apply_static_fallback(&config_path);
                            }
                        }
                    }
                    None => {
                        error!(
                            "renderer failed more than 5 times in a minute; falling back to a static wallpaper"
                        );
                        if let Ok(mut state) = snapshot.lock() {
                            state.renderer_error = Some(
                                "renderer failed repeatedly; static fallback active".to_owned(),
                            );
                        }
                        apply_static_fallback(&config_path);
                    }
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok(connection) => {
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(error) = handle_connection(connection, state).await {
                                warn!(%error, "ipc connection failed");
                            }
                        });
                    }
                    Err(error) => {
                        error!(%error, "failed to accept ipc connection");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }

    let _ = state.watch.send(WatchControl::Stop);
    if watch_handle.join().is_err() {
        warn!("library watcher thread panicked during shutdown");
    }
    let _ = command_tx.send(RenderCommand::Shutdown);
    if let Some(handle) = render_handle.take() {
        if handle.join().is_err() {
            warn!("render thread panicked during shutdown");
        }
    }
    Ok(())
}

/// Spawn the render thread and report why it exited (FR-6.5).
///
/// Panics are caught here so the supervisor can restart the renderer instead
/// of losing the whole daemon.
#[allow(clippy::too_many_arguments)]
fn spawn_render_thread(
    config: Config,
    config_path: PathBuf,
    commands: Arc<Mutex<std_mpsc::Receiver<RenderCommand>>>,
    loads: std_mpsc::Sender<LoadJob>,
    snapshot: Arc<Mutex<Snapshot>>,
    boot: Instant,
    waker: render::Waker,
    done: tokio::sync::mpsc::UnboundedSender<String>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("lwe-render".to_owned())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                render::run(
                    config,
                    config_path,
                    commands,
                    loads,
                    Arc::clone(&snapshot),
                    boot,
                    waker,
                )
            }));
            let message = match result {
                Ok(Ok(())) => "renderer stopped".to_owned(),
                Ok(Err(error)) => error,
                Err(payload) => payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "renderer panicked".to_owned()),
            };
            error!(%message, "render thread stopped");
            if let Ok(mut state) = snapshot.lock() {
                state.renderer_error = Some(message.clone());
            }
            let _ = done.send(message);
        })
        .context("spawning the render thread")
}

/// Show a static image on the OS desktop when the renderer cannot be restarted
/// (FR-6.5 fallback). Prefers an image assignment from the config; otherwise
/// restores the wallpaper that was active before the daemon started.
fn apply_static_fallback(config_path: &Path) {
    let config = Config::load_or_default(config_path).unwrap_or_default();
    let config_dir = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let backend = match lwe_platform::detect() {
        Ok(backend) => backend,
        Err(error) => {
            warn!(%error, "static fallback: no display backend");
            return;
        }
    };
    let mut backend = backend;

    let mut specs = Vec::new();
    if let Some(spec) = config
        .default
        .as_ref()
        .and_then(|entry| entry.wallpaper.clone())
    {
        specs.push(spec);
    }
    for entry in config.monitors.values() {
        if let Some(spec) = &entry.wallpaper {
            specs.push(spec.clone());
        }
    }

    let out_dir = lwe_core::paths::cache_dir().unwrap_or_else(|_| config_dir.clone());
    for spec in specs {
        let Ok(path) = resolve_locator(&spec, &config.general.library, &config_dir) else {
            continue;
        };
        let image_path = match spec.source() {
            WallpaperSource::Image => path,
            WallpaperSource::Package => {
                let Ok(package) = lwe_media::package::extract(&path, &out_dir) else {
                    continue;
                };
                if package.manifest.kind != lwe_media::package::PackageKind::Image {
                    continue;
                }
                package.entry
            }
            _ => continue,
        };
        let Ok(frame) = lwe_media::image::load_image_capped(&image_path, config.media.max_height)
        else {
            continue;
        };
        if std::fs::create_dir_all(&out_dir).is_err() {
            continue;
        }
        let out = out_dir.join("fallback.png");
        if lwe_media::image::save_png(&out, frame.width, frame.height, &frame.rgba).is_err() {
            continue;
        }
        match backend.set_desktop_wallpaper(&out) {
            Ok(true) => {
                info!(path = %out.display(), wallpaper = %spec, "static fallback wallpaper applied");
                return;
            }
            Ok(false) => break,
            Err(error) => {
                warn!(%error, "static fallback: could not set the desktop wallpaper");
                break;
            }
        }
    }

    backend.restore_desktop_wallpaper();
    info!("static fallback restored the previous desktop wallpaper");
}

async fn handle_connection(
    connection: ipc::transport::Connection,
    state: Arc<AppState>,
) -> anyhow::Result<()> {
    let (read_half, mut write_half) = tokio::io::split(connection);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if line.trim().is_empty() {
        return Ok(());
    }

    let request: Request = ipc::decode_line(line.trim()).context("decoding request")?;
    debug!(id = request.id, command = ?request.command, "handling request");
    let response = dispatch(&state, &request).await;
    let encoded = ipc::encode_line(&response).context("encoding response")?;
    write_half.write_all(encoded.as_bytes()).await?;
    write_half.flush().await?;
    Ok(())
}

async fn dispatch(state: &AppState, request: &Request) -> Response {
    let id = request.id;
    let payload = match &request.command {
        Command::Ping => Payload::Pong {
            version: VERSION.to_owned(),
            protocol: ipc::PROTOCOL_VERSION,
            pid: std::process::id(),
        },
        Command::Status => {
            let snapshot = snapshot(state);
            Payload::Status {
                version: VERSION.to_owned(),
                protocol: ipc::PROTOCOL_VERSION,
                uptime_secs: state.started.elapsed().as_secs(),
                monitors: snapshot.monitors.len(),
                config_path: state.config_path.display().to_string(),
                backend: snapshot.backend.clone(),
                paused: snapshot.paused,
                assignments: snapshot.assignments,
                attached: snapshot.attached,
                frame_drops: snapshot.frame_drops,
                gpu_frame_ms: snapshot.gpu_frame_ms,
                gpu_frame_max_ms: snapshot.gpu_frame_max_ms,
                startup_ms: snapshot.startup_ms,
                adapter: snapshot.adapter.clone(),
            }
        }
        Command::ListMonitors => Payload::Monitors {
            monitors: snapshot(state).monitors.clone(),
        },
        Command::ConfigPath => Payload::ConfigPath {
            path: state.config_path.display().to_string(),
        },
        Command::ConfigShow => match Config::load_or_default(&state.config_path) {
            Ok(config) => match config.to_toml() {
                Ok(toml) => Payload::Config { toml },
                Err(error) => return Response::err(id, error.to_string()),
            },
            Err(error) => return Response::err(id, error.to_string()),
        },
        Command::ConfigValidate => match Config::load(&state.config_path) {
            Ok(_) => Payload::Valid { valid: true },
            Err(error) => return Response::err(id, format!("invalid config: {error}")),
        },
        Command::SetWallpaper {
            monitor,
            all,
            spec,
            fit,
        } => match assign_wallpaper(state, monitor.as_deref(), *all, spec.clone(), *fit) {
            Ok(message) => Payload::Ack { message },
            Err(message) => return Response::err(id, message),
        },
        Command::GetWallpaper { monitor } => {
            match wallpaper_assignments(state, monitor.as_deref()) {
                Ok(entries) => Payload::Assignments { entries },
                Err(message) => return Response::err(id, message),
            }
        }
        Command::ClearWallpaper { monitor, all } => {
            match clear_wallpaper(state, monitor.as_deref(), *all) {
                Ok(message) => Payload::Ack { message },
                Err(message) => return Response::err(id, message),
            }
        }
        Command::Pause => {
            let _ = state.commands.send(RenderCommand::SetPaused(true));
            Payload::Ack {
                message: "rendering paused".to_owned(),
            }
        }
        Command::Resume => {
            let _ = state.commands.send(RenderCommand::SetPaused(false));
            Payload::Ack {
                message: "rendering resumed".to_owned(),
            }
        }
        Command::Reload => match Config::load_or_default(&state.config_path) {
            Ok(config) => {
                let folders = config.general.library.clone();
                let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
                let _ = state.watch.send(WatchControl::SetFolders(folders));
                Payload::Ack {
                    message: "config reloaded".to_owned(),
                }
            }
            Err(error) => return Response::err(id, format!("invalid config: {error}")),
        },
        Command::LibraryAdd { path } => match library_add(state, path) {
            Ok(message) => Payload::Ack { message },
            Err(message) => return Response::err(id, message),
        },
        Command::LibraryRemove { path } => match library_remove(state, path) {
            Ok(message) => Payload::Ack { message },
            Err(message) => return Response::err(id, message),
        },
        Command::LibraryList => match library_list(state) {
            Ok(folders) => Payload::Library {
                folders,
                total: None,
                errors: Vec::new(),
            },
            Err(message) => return Response::err(id, message),
        },
        Command::LibraryScan => match library_scan(state).await {
            Ok((folders, total, errors)) => Payload::Library {
                folders,
                total: Some(total),
                errors,
            },
            Err(message) => return Response::err(id, message),
        },
    };
    Response::ok(id, payload)
}

fn snapshot(state: &AppState) -> Snapshot {
    match state.snapshot.lock() {
        Ok(snapshot) => snapshot.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn assign_wallpaper(
    state: &AppState,
    monitor: Option<&str>,
    all: bool,
    spec: lwe_core::config::WallpaperSpec,
    fit: Option<lwe_core::config::Fit>,
) -> Result<String, String> {
    if all == monitor.is_some() {
        return Err("pass exactly one of `--monitor <id>` or `--all`".to_owned());
    }
    let mut config =
        Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    check_locator(&config, &state.config_path, &spec)?;

    let target = if all {
        config.set_default_wallpaper(spec.clone(), fit);
        "all monitors".to_owned()
    } else {
        let raw = monitor.unwrap_or_default();
        let id: MonitorId = raw
            .parse()
            .map_err(|_| format!("invalid monitor ID `{raw}`"))?;
        if !snapshot(state).monitors.iter().any(|known| known.id == id) {
            return Err(format!("monitor `{raw}` is not connected"));
        }
        config.set_monitor_wallpaper(&id, spec.clone(), fit);
        id.to_string()
    };

    config
        .save(&state.config_path)
        .map_err(|error| error.to_string())?;
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
    Ok(format!("assigned {spec} to {target}"))
}

/// Resolve effective assignments for `lwe get` (FR-5.1).
///
/// Without a monitor, returns one entry per connected monitor plus the
/// `default` entry. Precedence matches `lwe_core::assignment`: an explicit
/// monitor entry wins, and an entry without `wallpaper` is an opt-out.
fn wallpaper_assignments(
    state: &AppState,
    monitor: Option<&str>,
) -> Result<Vec<AssignmentEntry>, String> {
    let config = Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    let ids: Vec<String> = match monitor {
        Some(raw) => {
            let id: MonitorId = raw
                .parse()
                .map_err(|_| format!("invalid monitor ID `{raw}`"))?;
            vec![id.to_string()]
        }
        None => {
            let mut ids: Vec<String> = snapshot(state)
                .monitors
                .iter()
                .map(|m| m.id.to_string())
                .collect();
            ids.push(String::new());
            ids
        }
    };
    Ok(ids
        .iter()
        .map(|id| {
            if id.is_empty() {
                match &config.default {
                    Some(entry) => AssignmentEntry {
                        monitor: None,
                        scope: "default".to_owned(),
                        spec: entry.wallpaper.clone(),
                        fit: entry
                            .wallpaper
                            .as_ref()
                            .map(|_| entry.fit.unwrap_or_default()),
                    },
                    None => AssignmentEntry {
                        monitor: None,
                        scope: "none".to_owned(),
                        spec: None,
                        fit: None,
                    },
                }
            } else {
                resolve_entry(&config, id)
            }
        })
        .collect())
}

fn resolve_entry(config: &Config, id: &str) -> AssignmentEntry {
    let (scope, entry) = match config.monitors.get(id) {
        Some(entry) => ("monitor", Some(entry)),
        None => match &config.default {
            Some(entry) => ("default", Some(entry)),
            None => ("none", None),
        },
    };
    let spec = entry.and_then(|entry| entry.wallpaper.clone());
    let fit = spec
        .as_ref()
        .map(|_| entry.and_then(|entry| entry.fit).unwrap_or_default());
    AssignmentEntry {
        monitor: Some(id.to_owned()),
        scope: scope.to_owned(),
        spec,
        fit,
    }
}

fn clear_wallpaper(state: &AppState, monitor: Option<&str>, all: bool) -> Result<String, String> {
    if all == monitor.is_some() {
        return Err("pass exactly one of `--monitor <id>` or `--all`".to_owned());
    }
    let mut config =
        Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    let target = if all {
        config.default = None;
        "all monitors".to_owned()
    } else {
        let raw = monitor.unwrap_or_default();
        config.monitors.remove(raw);
        raw.to_owned()
    };
    config
        .save(&state.config_path)
        .map_err(|error| error.to_string())?;
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
    Ok(format!("cleared wallpaper for {target}"))
}

/// Reject an assignment whose file does not exist, before it hits the config.
fn check_locator(
    config: &Config,
    config_path: &std::path::Path,
    spec: &lwe_core::config::WallpaperSpec,
) -> Result<(), String> {
    if spec.source() == WallpaperSource::Shader
        && lwe_render::builtin_shader(spec.locator()).is_some()
    {
        return Ok(());
    }
    let config_dir = config_path.parent().unwrap_or(std::path::Path::new("."));
    resolve_locator(spec, &config.general.library, config_dir)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Library folders (FR-1.3, FR-5.1)
//
// The folder list lives in the config (`general.library`), which stays the
// single source of truth (INV-4); the daemon only edits and re-reads it.
// ---------------------------------------------------------------------------

fn library_list(state: &AppState) -> Result<Vec<LibraryFolder>, String> {
    let config = Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    Ok(config
        .general
        .library
        .iter()
        .map(|path| LibraryFolder {
            path: path.display().to_string(),
            exists: path.is_dir(),
            files: None,
        })
        .collect())
}

fn library_add(state: &AppState, raw: &str) -> Result<String, String> {
    let path = existing_folder(raw)?;
    let mut config =
        Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    if config
        .general
        .library
        .iter()
        .any(|known| same_path(known, &path))
    {
        return Err(format!("`{}` is already in the library", path.display()));
    }
    config.general.library.push(path.clone());
    config
        .save(&state.config_path)
        .map_err(|error| error.to_string())?;
    let folders = config.general.library.clone();
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
    let _ = state.watch.send(WatchControl::SetFolders(folders));
    Ok(format!("added `{}` to the library", path.display()))
}

fn library_remove(state: &AppState, raw: &str) -> Result<String, String> {
    let path = absolute_path(raw)?;
    let mut config =
        Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    let Some(index) = config
        .general
        .library
        .iter()
        .position(|known| same_path(known, &path))
    else {
        return Err(format!("`{}` is not in the library", path.display()));
    };
    config.general.library.remove(index);
    config
        .save(&state.config_path)
        .map_err(|error| error.to_string())?;
    let folders = config.general.library.clone();
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
    let _ = state.watch.send(WatchControl::SetFolders(folders));
    Ok(format!("removed `{}` from the library", path.display()))
}

/// Count media per folder from a fresh index, off the async threads (INV-5).
///
/// The walk itself lives in `lwe-media` ([`library::build_index`]); the index
/// is also saved to the cache so a later start can reuse it.
async fn library_scan(
    state: &AppState,
) -> Result<(Vec<LibraryFolder>, usize, Vec<String>), String> {
    let config = Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    let folders = config.general.library.clone();
    let index_file = library::index_path(&state.cache_dir);
    tokio::task::spawn_blocking(move || scan_with_index(&folders, &index_file))
        .await
        .map_err(|error| format!("library scan did not finish: {error}"))
}

fn scan_with_index(
    folders: &[PathBuf],
    index_file: &Path,
) -> (Vec<LibraryFolder>, usize, Vec<String>) {
    let index = library::build_index(folders);
    if let Err(error) = library::save(&index, index_file) {
        warn!(%error, "saving the library index after scan failed");
    }

    let mut entries = Vec::with_capacity(folders.len());
    let mut errors = Vec::new();
    let mut total = 0usize;
    for folder in folders {
        if !folder.is_dir() {
            errors.push(format!("folder `{}` does not exist", folder.display()));
            entries.push(LibraryFolder {
                path: folder.display().to_string(),
                exists: false,
                files: Some(0),
            });
            continue;
        }
        let files = index
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with(folder))
            .count();
        total += files;
        entries.push(LibraryFolder {
            path: folder.display().to_string(),
            exists: true,
            files: Some(files),
        });
    }
    (entries, total, errors)
}

/// Spawn the bridge thread that owns the watcher and the cached index.
///
/// The thread rebuilds and saves `library.json` on start, whenever the
/// folder list changes, and whenever the watcher reports a change — all off
/// the render and IPC threads (INV-5). Watcher failures only degrade to
/// manual scans (the pattern documented in `lwe-media::library`).
fn spawn_library_watch(
    cache_dir: PathBuf,
    initial_folders: Vec<PathBuf>,
) -> anyhow::Result<(std_mpsc::Sender<WatchControl>, std::thread::JoinHandle<()>)> {
    let (control_tx, control_rx) = std_mpsc::channel::<WatchControl>();
    let (event_tx, event_rx) = std_mpsc::channel::<LibraryEvent>();
    let handle = std::thread::Builder::new()
        .name("lwe-library".to_owned())
        .spawn(move || {
            let index_file = library::index_path(&cache_dir);
            let mut folders = initial_folders;
            let mut watcher = start_watcher(&folders, &event_tx);
            rebuild_index(&folders, &index_file);

            loop {
                match control_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(WatchControl::SetFolders(new_folders)) => {
                        folders = new_folders;
                        drop(watcher.take());
                        watcher = start_watcher(&folders, &event_tx);
                        rebuild_index(&folders, &index_file);
                    }
                    Ok(WatchControl::Stop) => break,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {
                        let mut changed = false;
                        while let Ok(event) = event_rx.try_recv() {
                            if matches!(event, LibraryEvent::Changed { .. }) {
                                changed = true;
                            }
                        }
                        if changed {
                            rebuild_index(&folders, &index_file);
                        }
                    }
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            drop(watcher);
        })
        .context("spawning the library bridge thread")?;
    Ok((control_tx, handle))
}

fn start_watcher(
    folders: &[PathBuf],
    events: &std_mpsc::Sender<LibraryEvent>,
) -> Option<LibraryWatcher> {
    if folders.is_empty() {
        return None;
    }
    match LibraryWatcher::start(folders.to_vec(), events.clone()) {
        Ok(watcher) => Some(watcher),
        Err(error) => {
            warn!(%error, "library watcher unavailable; refreshing on scan only");
            None
        }
    }
}

fn rebuild_index(folders: &[PathBuf], index_file: &Path) {
    let index = library::build_index(folders);
    match library::save(&index, index_file) {
        Ok(()) => debug!(entries = index.entries.len(), "library index rebuilt"),
        Err(error) => warn!(%error, "saving the library index failed"),
    }
}

fn existing_folder(raw: &str) -> Result<PathBuf, String> {
    let path = absolute_path(raw)?;
    if !path.exists() {
        return Err(format!("folder `{}` does not exist", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("`{}` is not a folder", path.display()));
    }
    Ok(path)
}

fn absolute_path(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("path must not be empty".to_owned());
    }
    std::path::absolute(raw).map_err(|error| format!("resolving `{raw}`: {error}"))
}

/// Compare paths the way the platform does: `~` expanded, relative entries
/// resolved, trailing separators ignored, and Windows paths case-insensitive.
fn same_path(left: &Path, right: &Path) -> bool {
    let left = comparable(left);
    let right = comparable(right);
    let left: Vec<_> = left.components().collect();
    let right: Vec<_> = right.components().collect();
    if cfg!(windows) {
        left.len() == right.len()
            && left.iter().zip(&right).all(|(a, b)| {
                a.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
            })
    } else {
        left == right
    }
}

/// Normalize a stored library path before comparing it with a CLI path.
fn comparable(path: &Path) -> PathBuf {
    let expanded = lwe_core::resolve::expand_tilde(&path.to_string_lossy());
    std::path::absolute(&expanded).unwrap_or(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lwe_core::ipc::transport::{self, Endpoint};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lwe-daemon-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("must create the temp dir");
        dir
    }

    /// A per-test endpoint so parallel tests never share a pipe or socket.
    fn unique_endpoint(label: &str) -> Endpoint {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let name = format!("lwe-{label}-{}-{unique}", std::process::id());
        #[cfg(windows)]
        let address = format!(r"\\.\pipe\{name}");
        #[cfg(not(windows))]
        let address = std::env::temp_dir()
            .join(format!("{name}.sock"))
            .display()
            .to_string();
        Endpoint::new(address)
    }

    fn test_state(config_path: PathBuf) -> Arc<AppState> {
        let (commands, _receiver) = std_mpsc::channel();
        let cache_dir = config_path
            .parent()
            .map(|parent| parent.join("cache"))
            .unwrap_or_else(|| PathBuf::from("cache"));
        let (watch, _thread) = spawn_library_watch(cache_dir.clone(), Vec::new())
            .expect("must spawn the library bridge thread");
        Arc::new(AppState {
            started: Instant::now(),
            config_path,
            cache_dir,
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
            commands,
            watch,
        })
    }

    async fn call(endpoint: &Endpoint, command: Command) -> Response {
        transport::call_at(endpoint, &Request { id: 1, command })
            .await
            .expect("ipc round-trip must succeed")
    }

    /// Drive real connections through `handle_connection`, like `lwed` does.
    fn spawn_daemon(endpoint: &Endpoint, state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
        let mut listener = transport::bind_at(endpoint).expect("must bind the test endpoint");
        tokio::spawn(async move {
            loop {
                let Ok(connection) = listener.accept().await else {
                    break;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let _ = handle_connection(connection, state).await;
                });
            }
        })
    }

    #[tokio::test]
    async fn library_commands_roundtrip_over_ipc() {
        let dir = temp_dir("library-ipc");
        let config_path = dir.join("config.toml");
        let wallpapers = dir.join("wallpapers");
        std::fs::create_dir_all(&wallpapers).expect("must create the library folder");
        std::fs::write(wallpapers.join("still.png"), b"x").expect("must write");
        std::fs::write(wallpapers.join("motion.webm"), b"x").expect("must write");
        std::fs::write(wallpapers.join("notes.txt"), b"x").expect("must write");

        let endpoint = unique_endpoint("library");
        let server = spawn_daemon(&endpoint, test_state(config_path.clone()));

        // Adding an existing folder persists it in the config.
        let response = call(
            &endpoint,
            Command::LibraryAdd {
                path: wallpapers.display().to_string(),
            },
        )
        .await;
        assert!(response.ok, "unexpected error: {:?}", response.error);
        let saved = Config::load(&config_path).expect("config must reload");
        assert_eq!(saved.general.library.len(), 1);
        let stored = saved.general.library[0].to_string_lossy().to_string();
        assert!(
            !stored.starts_with(r"\\?\"),
            "config paths must stay readable, got {stored}"
        );
        assert_eq!(
            saved.general.library[0],
            std::path::absolute(&wallpapers).expect("absolute path")
        );

        // Adding the same folder twice is rejected.
        let response = call(
            &endpoint,
            Command::LibraryAdd {
                path: wallpapers.display().to_string(),
            },
        )
        .await;
        assert!(!response.ok, "duplicates must be rejected");

        // A missing folder fails with an actionable message.
        let missing = dir.join("missing");
        let response = call(
            &endpoint,
            Command::LibraryAdd {
                path: missing.display().to_string(),
            },
        )
        .await;
        assert!(!response.ok);
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|error| error.contains("does not exist")),
            "unexpected error: {:?}",
            response.error
        );

        // `list` reports the folder without scanning it.
        match call(&endpoint, Command::LibraryList).await.payload {
            Some(Payload::Library {
                folders,
                total,
                errors,
            }) => {
                assert_eq!(folders.len(), 1);
                assert!(folders[0].exists);
                assert_eq!(folders[0].files, None);
                assert_eq!(total, None);
                assert!(errors.is_empty());
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // `scan` counts supported media only (png + webm, not txt).
        match call(&endpoint, Command::LibraryScan).await.payload {
            Some(Payload::Library { folders, total, .. }) => {
                assert_eq!(folders[0].files, Some(2));
                assert_eq!(total, Some(2));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // Removing an unknown folder is an error; removing the real one works.
        let response = call(
            &endpoint,
            Command::LibraryRemove {
                path: missing.display().to_string(),
            },
        )
        .await;
        assert!(!response.ok);
        let response = call(
            &endpoint,
            Command::LibraryRemove {
                path: wallpapers.display().to_string(),
            },
        )
        .await;
        assert!(response.ok, "unexpected error: {:?}", response.error);
        let saved = Config::load(&config_path).expect("config must reload");
        assert!(saved.general.library.is_empty());

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scan_reports_a_library_folder_that_disappeared() {
        let dir = temp_dir("library-vanished");
        let config_path = dir.join("config.toml");
        let mut config = Config::default();
        config.general.library.push(dir.join("gone"));
        config.save(&config_path).expect("must save config");

        let endpoint = unique_endpoint("library-vanished");
        let server = spawn_daemon(&endpoint, test_state(config_path));

        match call(&endpoint, Command::LibraryScan).await.payload {
            Some(Payload::Library {
                folders,
                total,
                errors,
            }) => {
                assert_eq!(folders.len(), 1);
                assert!(!folders[0].exists);
                assert_eq!(folders[0].files, Some(0));
                assert_eq!(total, Some(0));
                assert_eq!(errors.len(), 1);
            }
            other => panic!("unexpected response: {other:?}"),
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_detection_ignores_unknown_extensions() {
        use lwe_media::library::{MediaKind, media_kind};

        assert_eq!(media_kind(Path::new("a.PNG")), Some(MediaKind::Image));
        assert_eq!(media_kind(Path::new("a.mov")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("a.txt")), None);
        assert_eq!(media_kind(Path::new("no-extension")), None);
    }

    #[tokio::test]
    async fn get_wallpaper_resolves_monitor_default_and_opt_out() {
        let dir = temp_dir("get-wallpaper");
        let config_path = dir.join("config.toml");
        let mut config = Config::default();
        let one: MonitorId = "DP-1:0x01".parse().expect("monitor id");
        let two: MonitorId = "DP-2:0x02".parse().expect("monitor id");
        config.set_monitor_wallpaper(
            &one,
            "image:one.png".parse().expect("spec"),
            Some(lwe_core::config::Fit::Contain),
        );
        config.monitors.insert(
            two.to_string(),
            lwe_core::config::MonitorConfig {
                wallpaper: None,
                fit: Some(lwe_core::config::Fit::Stretch),
                ..Default::default()
            },
        );
        config.default = Some(lwe_core::config::MonitorConfig {
            wallpaper: Some("shader:plasma".parse().expect("spec")),
            fit: None,
            ..Default::default()
        });
        config.save(&config_path).expect("must save config");

        let endpoint = unique_endpoint("get-wallpaper");
        let server = spawn_daemon(&endpoint, test_state(config_path));

        let response = call(
            &endpoint,
            Command::GetWallpaper {
                monitor: Some("DP-1:0x01".to_owned()),
            },
        )
        .await;
        match response.payload {
            Some(Payload::Assignments { entries }) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].scope, "monitor");
                assert_eq!(
                    entries[0].spec.as_ref().map(ToString::to_string),
                    Some("image:one.png".to_owned())
                );
                assert_eq!(entries[0].fit, Some(lwe_core::config::Fit::Contain));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // An explicit entry without `wallpaper` is an opt-out, not default.
        let response = call(
            &endpoint,
            Command::GetWallpaper {
                monitor: Some("DP-2:0x02".to_owned()),
            },
        )
        .await;
        match response.payload {
            Some(Payload::Assignments { entries }) => {
                assert_eq!(entries[0].scope, "monitor");
                assert!(entries[0].spec.is_none());
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // Unknown monitor falls back to `[default]`.
        let response = call(
            &endpoint,
            Command::GetWallpaper {
                monitor: Some("HDMI-1:0x03".to_owned()),
            },
        )
        .await;
        match response.payload {
            Some(Payload::Assignments { entries }) => {
                assert_eq!(entries[0].scope, "default");
                assert_eq!(
                    entries[0].spec.as_ref().map(ToString::to_string),
                    Some("shader:plasma".to_owned())
                );
            }
            other => panic!("unexpected response: {other:?}"),
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_detection_normalizes_paths() {
        let base = std::path::absolute("wallpapers").expect("absolute path");
        let mut with_separator = base.clone().into_os_string();
        with_separator.push(std::path::MAIN_SEPARATOR.to_string());
        assert!(same_path(&base, Path::new(&with_separator)));
        assert!(same_path(&base, &base.join(".")));

        #[cfg(windows)]
        {
            let upper = base.to_string_lossy().to_uppercase();
            assert!(same_path(&base, Path::new(&upper)));
        }
    }
}
