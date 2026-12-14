//! `lwed` — LWEngine background daemon.
//!
//! Threads:
//!
//! * the tokio runtime runs the IPC control plane and config edits;
//! * a loader thread decodes wallpapers;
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
use lwe_core::ipc::{self, Command, LibraryFolder, Payload, Request, Response};
use lwe_core::monitor::MonitorId;
use lwe_core::paths::ProjectPaths;
use lwe_core::resolve::resolve_locator;
use lwe_core::{VERSION, logging};
use lwe_platform::MonitorInfo;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, error, info, warn};

use crate::render::{Command as RenderCommand, LoadJob, Snapshot};

/// Video extensions counted by `lwe library scan` (FR-2.2).
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "webm"];

/// Guard rails so one huge or deeply nested folder cannot stall the daemon.
const MAX_SCAN_DEPTH: usize = 16;
const MAX_SCAN_ENTRIES: usize = 100_000;

#[derive(Debug, Parser)]
#[command(name = "lwed", version, about = "LWEngine background daemon")]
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
    snapshot: Arc<Mutex<Snapshot>>,
    commands: std_mpsc::Sender<RenderCommand>,
}

fn main() {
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
    if let Err(error) = runtime.block_on(run(args)) {
        eprintln!("lwed: {error:#}");
        std::process::exit(1);
    }
}

async fn run(args: Args) -> anyhow::Result<()> {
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

    // Seed status with a short-lived backend so `lwe status` is useful before
    // the render thread publishes its first snapshot.
    let (initial_monitors, backend_name) = match lwe_platform::detect() {
        Ok(backend) => (
            backend.monitors().unwrap_or_default(),
            backend.name().to_owned(),
        ),
        Err(error) => {
            warn!(%error, "no display backend available");
            (Vec::new(), "none".to_owned())
        }
    };

    let snapshot = Arc::new(Mutex::new(Snapshot {
        monitors: initial_monitors.clone(),
        backend: backend_name.clone(),
        ..Snapshot::default()
    }));

    let (command_tx, command_rx) = std_mpsc::channel::<RenderCommand>();
    let (load_tx, load_rx) = std_mpsc::channel::<LoadJob>();
    render::spawn_loader(load_rx, command_tx.clone());

    let render_handle = {
        let snapshot = Arc::clone(&snapshot);
        let config_path = config_path.clone();
        std::thread::Builder::new()
            .name("lwe-render".to_owned())
            .spawn(move || {
                if let Err(error) = render::run(
                    config,
                    config_path,
                    command_rx,
                    load_tx,
                    Arc::clone(&snapshot),
                ) {
                    error!(%error, "render thread stopped");
                    if let Ok(mut state) = snapshot.lock() {
                        state.renderer_error = Some(error);
                    }
                }
            })
            .context("spawning the render thread")?
    };

    let state = Arc::new(AppState {
        started: Instant::now(),
        config_path,
        snapshot,
        commands: command_tx.clone(),
    });

    let monitors: Vec<MonitorInfo> = initial_monitors;
    info!(
        backend = %backend_name,
        monitors = monitors.len(),
        "display backend ready"
    );

    let mut listener = ipc::transport::bind().context("binding the IPC listener")?;
    info!("ipc listener ready");

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("shutdown signal received");
                break;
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

    let _ = command_tx.send(RenderCommand::Shutdown);
    if render_handle.join().is_err() {
        warn!("render thread panicked during shutdown");
    }
    Ok(())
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
                let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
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
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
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
    let _ = state.commands.send(RenderCommand::Config(Box::new(config)));
    Ok(format!("removed `{}` from the library", path.display()))
}

/// Walk every library folder off the async threads (INV-5).
async fn library_scan(
    state: &AppState,
) -> Result<(Vec<LibraryFolder>, usize, Vec<String>), String> {
    let config = Config::load_or_default(&state.config_path).map_err(|error| error.to_string())?;
    let folders = config.general.library.clone();
    tokio::task::spawn_blocking(move || scan_folders(&folders))
        .await
        .map_err(|error| format!("library scan did not finish: {error}"))
}

fn scan_folders(folders: &[PathBuf]) -> (Vec<LibraryFolder>, usize, Vec<String>) {
    let mut entries = Vec::with_capacity(folders.len());
    let mut errors = Vec::new();
    let mut total = 0usize;
    for folder in folders {
        let (files, exists) = match scan_folder(folder) {
            Ok(files) => (files, true),
            Err(error) => {
                errors.push(error);
                (0, folder.is_dir())
            }
        };
        total += files;
        entries.push(LibraryFolder {
            path: folder.display().to_string(),
            exists,
            files: Some(files),
        });
    }
    (entries, total, errors)
}

/// Count supported media files below `root`, skipping symlinks (cycle safety).
fn scan_folder(root: &Path) -> Result<usize, String> {
    if !root.is_dir() {
        return Err(format!("folder `{}` does not exist", root.display()));
    }

    let mut files = 0usize;
    let mut seen = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                return Err(format!("reading `{}`: {error}", dir.display()));
            }
            // One unreadable subfolder must not abort the whole scan.
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_SCAN_ENTRIES {
                tracing::warn!(
                    root = %root.display(),
                    limit = MAX_SCAN_ENTRIES,
                    "library scan truncated"
                );
                break 'walk;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_SCAN_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            if is_media_file(&entry.path()) {
                files += 1;
            }
        }
    }
    Ok(files)
}

fn is_media_file(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    lwe_media::image::SUPPORTED_EXTENSIONS.contains(&extension.as_str())
        || VIDEO_EXTENSIONS.contains(&extension.as_str())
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
        Arc::new(AppState {
            started: Instant::now(),
            config_path,
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
            commands,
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
        assert!(is_media_file(Path::new("a.PNG")));
        assert!(is_media_file(Path::new("a.mov")));
        assert!(!is_media_file(Path::new("a.txt")));
        assert!(!is_media_file(Path::new("no-extension")));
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
