//! `lwe` — command-line control for LWEngine.

use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context as _, bail};
use clap::{Parser, Subcommand, ValueEnum};
use lwe_core::VERSION;
use lwe_core::config::{Config, ConfigError, Fit, WallpaperSpec};
use lwe_core::ipc::{self, Command as IpcCommand, Payload, Request};
use lwe_core::paths::ProjectPaths;

#[derive(Debug, Parser)]
#[command(name = "lwe", version, about = "Control the LWEngine daemon")]
struct Cli {
    /// Machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Check that the daemon is running.
    Ping,
    /// Show daemon status: uptime, backend, monitors.
    Status,
    /// Assign a wallpaper to one monitor or to every monitor.
    Set {
        /// Wallpaper reference, e.g. `image:C:/Pictures/a.png` or `shader:plasma`.
        spec: String,
        /// Stable monitor ID from `lwe list`.
        #[arg(long, value_name = "ID")]
        monitor: Option<String>,
        /// Apply to every monitor without an explicit assignment.
        #[arg(long)]
        all: bool,
        /// How the image is scaled to the monitor.
        #[arg(long, value_enum)]
        fit: Option<FitArg>,
    },
    /// Remove the wallpaper assignment for one monitor or the default.
    Clear {
        #[arg(long, value_name = "ID")]
        monitor: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Stop rendering without changing the config.
    Pause,
    /// Resume rendering after `pause`.
    Resume,
    /// Re-read the config from disk.
    Reload,
    /// Manage the folders scanned for wallpapers.
    Library {
        #[command(subcommand)]
        command: LibraryCommand,
    },
    /// List monitors with their stable IDs.
    List,
    /// Inspect or validate the configuration file.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Diagnose the installation.
    Doctor,
    /// Print the tail of the daemon log.
    Logs {
        /// Number of lines to print.
        #[arg(long, default_value_t = 50)]
        tail: usize,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the config file path.
    Path,
    /// Print the effective config as TOML.
    Show,
    /// Validate the config file.
    Validate,
}

#[derive(Debug, Subcommand)]
enum LibraryCommand {
    /// Add a folder to the wallpaper library.
    Add {
        /// Folder that contains wallpapers.
        #[arg(value_name = "PATH")]
        path: String,
    },
    /// Remove a folder from the wallpaper library.
    Remove {
        /// Folder to remove from the library.
        #[arg(value_name = "PATH")]
        path: String,
    },
    /// List the library folders.
    List,
    /// Count supported media files in every library folder.
    Scan,
}

/// CLI-side fit mode; mirrors [`Fit`] so core stays free of clap.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum FitArg {
    Cover,
    Contain,
    Stretch,
    Center,
}

impl From<FitArg> for Fit {
    fn from(value: FitArg) -> Self {
        match value {
            FitArg::Cover => Self::Cover,
            FitArg::Contain => Self::Contain,
            FitArg::Stretch => Self::Stretch,
            FitArg::Center => Self::Center,
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("lwe: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        CliCommand::Ping => {
            let payload = send(IpcCommand::Ping).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Status => {
            let payload = send(IpcCommand::Status).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Set {
            spec,
            monitor,
            all,
            fit,
        } => {
            let spec: WallpaperSpec = spec
                .parse()
                .with_context(|| format!("invalid wallpaper spec `{spec}`"))?;
            if all == monitor.is_some() {
                bail!("pass exactly one of `--monitor <id>` or `--all`");
            }
            let payload = send(IpcCommand::SetWallpaper {
                monitor,
                all,
                spec,
                fit: fit.map(Fit::from),
            })
            .await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Clear { monitor, all } => {
            if all == monitor.is_some() {
                bail!("pass exactly one of `--monitor <id>` or `--all`");
            }
            let payload = send(IpcCommand::ClearWallpaper { monitor, all }).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Pause => {
            let payload = send(IpcCommand::Pause).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Resume => {
            let payload = send(IpcCommand::Resume).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Reload => {
            let payload = send(IpcCommand::Reload).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Library { command } => {
            let command = match command {
                LibraryCommand::Add { path } => IpcCommand::LibraryAdd { path },
                LibraryCommand::Remove { path } => IpcCommand::LibraryRemove { path },
                LibraryCommand::List => IpcCommand::LibraryList,
                LibraryCommand::Scan => IpcCommand::LibraryScan,
            };
            let payload = send(command).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::List => {
            let payload = send(IpcCommand::ListMonitors).await?;
            print_payload(&payload, cli.json);
        }
        CliCommand::Config { command } => config_command(command, cli.json)?,
        CliCommand::Doctor => {
            if !doctor(cli.json).await? {
                std::process::exit(1);
            }
        }
        CliCommand::Logs { tail } => logs(tail)?,
    }
    Ok(())
}

async fn send(command: IpcCommand) -> anyhow::Result<Payload> {
    let response = ipc::transport::call(&Request { id: 1, command })
        .await
        .context("failed to reach lwed; is the daemon running?")?;
    if !response.ok {
        bail!(
            "{}",
            response
                .error
                .unwrap_or_else(|| "daemon reported an error".to_owned())
        );
    }
    response
        .payload
        .context("daemon returned an empty response")
}

fn config_command(command: ConfigCommand, json: bool) -> anyhow::Result<()> {
    let paths = ProjectPaths::resolve().context("resolving per-user directories")?;
    let path = paths.config_file();

    match command {
        ConfigCommand::Path => {
            if json {
                println!("{}", serde_json::json!({ "path": path }));
            } else {
                println!("{}", path.display());
            }
        }
        ConfigCommand::Show => {
            let config = Config::load_or_default(&path).context("loading config")?;
            let toml = config.to_toml().context("serializing config")?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "path": path,
                        "toml": toml,
                    })
                );
            } else {
                print!("{toml}");
            }
        }
        ConfigCommand::Validate => {
            let outcome = if path.exists() {
                match Config::load(&path) {
                    Ok(_) => Ok(()),
                    Err(ConfigError::Read { source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            } else {
                Ok(())
            };

            match outcome {
                Ok(()) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "path": path,
                                "valid": true,
                                "exists": path.exists(),
                            })
                        );
                    } else if path.exists() {
                        println!("config valid: {}", path.display());
                    } else {
                        println!("no config file at {}; defaults are valid", path.display());
                    }
                }
                Err(error) => {
                    return Err(error).context("config validation failed");
                }
            }
        }
    }
    Ok(())
}

fn print_payload(payload: &Payload, json: bool) {
    if json {
        match serde_json::to_string_pretty(payload) {
            Ok(text) => println!("{text}"),
            Err(error) => eprintln!("lwe: failed to encode JSON: {error}"),
        }
        return;
    }

    match payload {
        Payload::Pong {
            version,
            protocol,
            pid,
        } => println!("lwed {version} (protocol {protocol}), pid {pid}"),
        Payload::Status {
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
        } => {
            println!("lwed {version} (protocol {protocol})");
            println!("backend:    {backend}");
            println!("uptime:     {uptime_secs}s");
            println!("monitors:   {monitors}");
            println!("wallpapers: {assignments} assigned, {attached} rendering");
            println!("frame drops:{frame_drops}");
            match gpu_frame_ms {
                Some(ms) => {
                    let worst = gpu_frame_max_ms.unwrap_or(*ms);
                    println!("gpu frame:  {ms:.2} ms average, {worst:.2} ms worst");
                }
                None => println!("gpu frame:  unavailable (no GPU content or no timestamps)"),
            }
            match startup_ms {
                Some(ms) => println!("startup:    {ms:.0} ms to first frame"),
                None => println!("startup:    no wallpaper shown yet"),
            }
            println!("paused:     {paused}");
            println!("config:     {config_path}");
        }
        Payload::Ack { message } => println!("{message}"),
        Payload::Monitors { monitors } => {
            if monitors.is_empty() {
                println!("no monitors detected");
                return;
            }
            println!(
                "{:<30} {:<24} {:>11} {:>6} {:>10}",
                "ID", "NAME", "RESOLUTION", "SCALE", "REFRESH"
            );
            for monitor in monitors {
                let refresh = monitor
                    .refresh_hz
                    .map_or_else(|| "-".to_owned(), |hz| format!("{hz:.0} Hz"));
                println!(
                    "{:<30} {:<24} {:>11} {:>6.2} {:>10}",
                    monitor.id.as_str(),
                    monitor.name,
                    format!("{}x{}", monitor.size_px.0, monitor.size_px.1),
                    monitor.scale,
                    refresh,
                );
            }
        }
        Payload::ConfigPath { path } => println!("{path}"),
        Payload::Config { toml } => print!("{toml}"),
        Payload::Valid { valid } => println!("config valid: {valid}"),
        Payload::Library {
            folders,
            total,
            errors,
        } => {
            if folders.is_empty() {
                println!("library is empty; add a folder with `lwe library add <path>`");
            } else {
                println!("{:<60} {:>6} {:>5}", "PATH", "EXISTS", "FILES");
                for folder in folders {
                    let exists = if folder.exists { "yes" } else { "no" };
                    let files = folder
                        .files
                        .map_or_else(|| "-".to_owned(), |n| n.to_string());
                    println!("{:<60} {:>6} {:>5}", folder.path, exists, files);
                }
            }
            if let Some(total) = total {
                println!("{total} media file(s)");
            }
            for error in errors {
                eprintln!("warning: {error}");
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    const fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug)]
struct Check {
    name: &'static str,
    level: Level,
    detail: String,
}

async fn doctor(json: bool) -> anyhow::Result<bool> {
    let paths = ProjectPaths::resolve().context("resolving per-user directories")?;
    let config_path = paths.config_file();
    let mut checks = Vec::new();

    checks.push(Check {
        name: "platform",
        level: Level::Ok,
        detail: format!(
            "{}-{} (lwe {VERSION})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    });

    let config = if config_path.exists() {
        match Config::load(&config_path) {
            Ok(config) => {
                checks.push(Check {
                    name: "config",
                    level: Level::Ok,
                    detail: config_path.display().to_string(),
                });
                Some(config)
            }
            Err(error) => {
                checks.push(Check {
                    name: "config",
                    level: Level::Fail,
                    detail: format!("{}: {error}", config_path.display()),
                });
                None
            }
        }
    } else {
        checks.push(Check {
            name: "config",
            level: Level::Warn,
            detail: format!("{} not found; defaults will be used", config_path.display()),
        });
        Some(Config::default())
    };

    if let Some(config) = &config {
        if config.general.library.is_empty() {
            checks.push(Check {
                name: "library",
                level: Level::Warn,
                detail: "no library folders configured".to_owned(),
            });
        } else {
            let missing: Vec<_> = config
                .general
                .library
                .iter()
                .filter(|path| !path.exists())
                .map(|path| path.display().to_string())
                .collect();
            if missing.is_empty() {
                checks.push(Check {
                    name: "library",
                    level: Level::Ok,
                    detail: format!("{} folder(s) available", config.general.library.len()),
                });
            } else {
                checks.push(Check {
                    name: "library",
                    level: Level::Warn,
                    detail: format!("missing folder(s): {}", missing.join(", ")),
                });
            }
        }
    }

    let log_dir = paths.log_dir();
    let logs_ok = std::fs::create_dir_all(&log_dir).is_ok()
        && std::fs::write(log_dir.join(".probe"), b"lwe").is_ok();
    let _ = std::fs::remove_file(log_dir.join(".probe"));
    checks.push(Check {
        name: "logs",
        level: if logs_ok { Level::Ok } else { Level::Fail },
        detail: log_dir.display().to_string(),
    });

    let pong = ipc::transport::call(&Request {
        id: 1,
        command: IpcCommand::Ping,
    })
    .await;
    match pong {
        Ok(response) if response.ok => {
            let detail = response.payload.as_ref().and_then(|payload| match payload {
                Payload::Pong {
                    version, protocol, ..
                } => Some(format!("lwed {version} (protocol {protocol})")),
                _ => None,
            });
            let level = if response.payload.as_ref().is_some_and(|payload| {
                matches!(payload, Payload::Pong { protocol, .. } if *protocol == ipc::PROTOCOL_VERSION)
            }) {
                Level::Ok
            } else {
                Level::Fail
            };
            checks.push(Check {
                name: "daemon",
                level,
                detail: detail.unwrap_or_else(|| "running".to_owned()),
            });
        }
        _ => checks.push(Check {
            name: "daemon",
            level: Level::Warn,
            detail: "not running (start lwed to control wallpapers)".to_owned(),
        }),
    }

    let all_ok = checks.iter().all(|check| check.level != Level::Fail);

    if json {
        let checks: Vec<_> = checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "name": check.name,
                    "level": check.level.label(),
                    "detail": check.detail,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "ok": all_ok,
                "checks": checks,
            })
        );
    } else {
        for check in &checks {
            println!(
                "[{:<4}] {:<10} {}",
                check.level.label(),
                check.name,
                check.detail
            );
        }
        if !all_ok {
            eprintln!("doctor: one or more checks failed");
        }
    }

    Ok(all_ok)
}

fn logs(tail: usize) -> anyhow::Result<()> {
    let paths = ProjectPaths::resolve().context("resolving per-user directories")?;
    let log_dir = paths.log_dir();
    let Some(path) = latest_log_file(&log_dir) else {
        println!("no log files in {}", log_dir.display());
        return Ok(());
    };

    let contents =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(tail);
    for line in &lines[start..] {
        println!("{line}");
    }
    Ok(())
}

fn latest_log_file(dir: &Path) -> Option<std::path::PathBuf> {
    let mut entries: Vec<(SystemTime, std::path::PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("lwed.log"))
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    entries.sort();
    entries.pop().map(|(_, path)| path)
}
