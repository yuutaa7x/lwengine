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

mod render;

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Context as _;
use clap::Parser;
use lwe_core::config::{Config, ConfigError, WallpaperSource};
use lwe_core::ipc::{self, Command, Payload, Request, Response};
use lwe_core::monitor::MonitorId;
use lwe_core::paths::ProjectPaths;
use lwe_core::resolve::resolve_locator;
use lwe_core::{VERSION, logging};
use lwe_platform::MonitorInfo;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, error, info, warn};

use crate::render::{Command as RenderCommand, LoadJob, Snapshot};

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
}

struct AppState {
    started: Instant,
    config_path: PathBuf,
    snapshot: Arc<Mutex<Snapshot>>,
    commands: std_mpsc::Sender<RenderCommand>,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("lwed: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let args = Args::parse();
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
    let response = dispatch(&state, &request);
    let encoded = ipc::encode_line(&response).context("encoding response")?;
    write_half.write_all(encoded.as_bytes()).await?;
    write_half.flush().await?;
    Ok(())
}

fn dispatch(state: &AppState, request: &Request) -> Response {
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
