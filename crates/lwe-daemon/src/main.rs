//! `lwed` — LWEngine background daemon (M0 skeleton).
//!
//! M0 scope: configuration, logging, monitor enumeration through the platform
//! backend, and the local IPC control plane. Wallpaper attachment and the
//! render loop arrive in M1.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context as _;
use clap::Parser;
use lwe_core::config::{Config, ConfigError};
use lwe_core::ipc::{self, Command, Payload, Request, Response};
use lwe_core::paths::ProjectPaths;
use lwe_core::{VERSION, logging, policy};
use lwe_platform::MonitorInfo;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, error, info, warn};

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
    monitors: Vec<MonitorInfo>,
    backend_name: &'static str,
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

    // M0 has no surface rendering yet, but policy is already wired so M1 only
    // has to feed environment facts into it.
    let power_policy = policy::PowerPolicy {
        pause_on_fullscreen: config.general.pause_on_fullscreen,
        pause_on_battery_below: config.general.pause_on_battery_below,
    };
    let initial_state = policy::decide(&policy::EnvironmentState::default(), &power_policy);
    debug!(?initial_state, "initial playback state");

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
    if monitors.is_empty() {
        warn!("no monitors detected");
    }
    info!(
        backend = backend.name(),
        monitors = monitors.len(),
        capabilities = ?backend.capabilities(),
        "display backend ready"
    );

    if args.once {
        info!("--once requested; exiting");
        return Ok(());
    }

    let state = Arc::new(AppState {
        started: Instant::now(),
        config_path,
        monitors,
        backend_name: backend.name(),
    });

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
    let payload = match request.command {
        Command::Ping => Payload::Pong {
            version: VERSION.to_owned(),
            protocol: ipc::PROTOCOL_VERSION,
            pid: std::process::id(),
        },
        Command::Status => Payload::Status {
            version: VERSION.to_owned(),
            protocol: ipc::PROTOCOL_VERSION,
            uptime_secs: state.started.elapsed().as_secs(),
            monitors: state.monitors.len(),
            config_path: state.config_path.display().to_string(),
            backend: state.backend_name.to_owned(),
        },
        Command::ListMonitors => Payload::Monitors {
            monitors: state.monitors.clone(),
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
    };
    Response::ok(id, payload)
}
