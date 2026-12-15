//! `lwe-bench` — performance harness.
//!
//! Four scenarios:
//!
//! - `gradient` (default): offscreen gradient. Measures CPU-side frame encoding
//!   and submission cost, not GPU execution time.
//! - `video`: samples a **running** `lwed` over IPC and reports the numbers the
//!   M2 exit criteria ask for: frame drops, CPU time (NFR-2) and private working
//!   set (NFR-4) of the daemon process.
//! - `gpu`: samples the daemon's own GPU timing for the attached content
//!   (NFR-3): ≤ 4 ms per 1080p video frame, ≤ 2 ms for a simple shader.
//! - `idle`: samples a **running** `lwed` that shows a still image and reports
//!   CPU time as a share of one core (NFR-1). `--file` assigns an image first.
//!
//! `video`, `gpu` and `idle` measure the product as shipped, so a daemon must
//! already render that content. `--file` assigns it first. The daemon is left
//! running.

use std::path::PathBuf;
use std::str::FromStr as _;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use clap::Parser;
use lwe_core::config::WallpaperSpec;
use lwe_core::ipc::{Command, Payload, Request, transport};
use lwe_render::{Gpu, Gradient, Offscreen};

/// NFR-4: private working set of `lwed` (the memory Task Manager shows).
const MAX_PRIVATE_WORKING_SET_MB: f64 = 150.0;
/// Dropped frames as a share of expected frames, an M2 exit criterion. NFR-3 is
/// GPU time per frame, which the `gpu` scenario measures.
const MAX_DROP_PERCENT: f64 = 0.5;
/// NFR-2: CPU time as a share of one core while a video plays.
const MAX_CPU_PERCENT: f64 = 8.0;
/// NFR-1: CPU time as a share of one core while a still image is on screen.
const MAX_IDLE_CPU_PERCENT: f64 = 2.0;
/// NFR-3: GPU time per frame, 1080p video.
const MAX_GPU_MS_VIDEO: f64 = 4.0;

#[derive(Debug, Parser)]
#[command(name = "lwe-bench", version, about = "LWEngine benchmarks")]
struct Args {
    /// Scenario: `gradient` (offscreen submit cost), `video`, `gpu` or `idle`
    /// (running `lwed`).
    #[arg(long, default_value = "gradient", value_parser = ["gradient", "video", "gpu", "idle"])]
    scenario: String,

    /// Number of measured frames (`gradient`).
    #[arg(long, default_value_t = 300)]
    frames: u32,

    /// Target size as WIDTHxHEIGHT (`gradient`).
    #[arg(long, default_value = "1920x1080")]
    size: String,

    /// How long to sample: `30s`, `10m`, `1h`, or plain seconds (`video`).
    #[arg(long, default_value = "60s")]
    duration: String,

    /// Sampling interval, same syntax as `--duration` (`video`).
    #[arg(long, default_value = "1s")]
    interval: String,

    /// Source frame rate of the video; used to count expected frames (`video`).
    #[arg(long, default_value_t = 30.0)]
    fps: f64,

    /// Assign this file to every monitor before sampling: a video for `video`
    /// and `gpu`, an image for `idle`.
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,

    /// NFR-3 bound for `gpu`, in milliseconds: 4 for 1080p video, 2 for a
    /// simple shader.
    #[arg(long, default_value_t = MAX_GPU_MS_VIDEO)]
    max_gpu_ms: f64,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    match args.scenario.as_str() {
        "video" => run_video(&args),
        "gpu" => run_gpu(&args),
        "idle" => run_idle(&args),
        _ => run_gradient(&args),
    }
}

// ---------------------------------------------------------------------------
// gradient: offscreen submit cost
// ---------------------------------------------------------------------------

fn run_gradient(args: &Args) -> anyhow::Result<()> {
    if args.frames == 0 {
        bail!("--frames must be greater than zero");
    }
    let (width, height) = parse_size(&args.size)?;

    let gpu = Gpu::new_blocking().context("acquiring a GPU device")?;
    let info = gpu.adapter_info();
    println!(
        "lwe-bench: offscreen gradient {width}x{height}, {} frames",
        args.frames
    );
    println!(
        "adapter:   {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );

    let target = Offscreen::new(gpu.device(), (width, height));
    let gradient = Gradient::new(gpu.device(), target.format());

    // Warm up pipelines and driver caches.
    for frame in 0..10u32 {
        gradient.draw(
            gpu.device(),
            gpu.queue(),
            target.view(),
            frame as f32 / 60.0,
            (width, height),
        );
    }

    let started = Instant::now();
    let mut samples = Vec::with_capacity(args.frames as usize);
    for frame in 0..args.frames {
        let frame_started = Instant::now();
        gradient.draw(
            gpu.device(),
            gpu.queue(),
            target.view(),
            (10 + frame) as f32 / 60.0,
            (width, height),
        );
        samples.push(frame_started.elapsed());
    }
    let total = started.elapsed();

    samples.sort_unstable();
    let percentile = |fraction: f64| -> f64 {
        let index = ((samples.len() - 1) as f64 * fraction).round() as usize;
        samples[index].as_secs_f64() * 1_000.0
    };

    println!(
        "frames:    {} in {:.2}s ({:.1} fps submit rate)",
        args.frames,
        total.as_secs_f64(),
        f64::from(args.frames) / total.as_secs_f64()
    );
    println!(
        "cpu/frame: p50 {:.3} ms, p95 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
        percentile(0.50),
        percentile(0.95),
        percentile(0.99),
        percentile(1.0),
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// video: end-to-end sample of a running daemon
// ---------------------------------------------------------------------------

fn run_video(args: &Args) -> anyhow::Result<()> {
    let duration = parse_duration(&args.duration)?;
    let interval = parse_duration(&args.interval)?;
    if args.fps <= 0.0 {
        bail!("--fps must be greater than zero");
    }
    if interval.is_zero() || duration.is_zero() {
        bail!("--duration and --interval must be greater than zero");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building the tokio runtime")?;
    let passed = runtime.block_on(sample_daemon(args, duration, interval))?;
    if !passed {
        std::process::exit(1);
    }
    Ok(())
}

/// One sample of the daemon's live counters.
struct Sample {
    drops: u64,
    rss_bytes: Option<u64>,
    private_bytes: Option<u64>,
    cpu_time: Option<Duration>,
}

async fn sample_daemon(
    args: &Args,
    duration: Duration,
    interval: Duration,
) -> anyhow::Result<bool> {
    let Payload::Pong { pid, version, .. } = send(1, Command::Ping).await? else {
        bail!("lwed answered `ping` with an unexpected payload");
    };
    println!(
        "lwe-bench: lwed {version} (pid {pid}), target {} fps",
        args.fps
    );

    if let Some(file) = &args.file {
        // `absolute` keeps a normal `C:\...` form; `canonicalize` would add the
        // `\\?\` verbatim prefix on Windows and store it in the config.
        let path =
            std::path::absolute(file).with_context(|| format!("resolving `{}`", file.display()))?;
        let spec = WallpaperSpec::from_str(&format!("video:{}", path.display()))
            .context("building a video wallpaper spec")?;
        send(
            2,
            Command::SetWallpaper {
                monitor: None,
                all: true,
                spec,
                fit: None,
            },
        )
        .await?;
        println!("assigned:  {}", path.display());
    }

    let Payload::Status {
        frame_drops,
        attached,
        ..
    } = send(3, Command::Status).await?
    else {
        bail!("lwed answered `status` with an unexpected payload");
    };
    if attached == 0 {
        bail!(
            "no monitor is rendering; start a video with `lwe set video:<file> --all` or pass --file"
        );
    }

    let started = Instant::now();
    let baseline_stats = lwe_platform::process_stats(pid);
    let baseline = Sample {
        drops: frame_drops,
        rss_bytes: baseline_stats.map(|stats| stats.working_set_bytes),
        private_bytes: baseline_stats.map(|stats| stats.private_working_set_bytes),
        cpu_time: baseline_stats.map(|stats| stats.cpu_time),
    };

    let mut samples = 0u32;
    let mut next_print = Duration::ZERO;
    let mut last = Sample {
        drops: frame_drops,
        rss_bytes: baseline.rss_bytes,
        private_bytes: baseline.private_bytes,
        cpu_time: baseline.cpu_time,
    };
    let mut private_mb: Vec<f64> = Vec::new();

    while started.elapsed() < duration {
        tokio::time::sleep(interval).await;
        let Payload::Status {
            frame_drops,
            attached,
            ..
        } = send(10 + u64::from(samples), Command::Status).await?
        else {
            bail!("lwed answered `status` with an unexpected payload");
        };
        let stats = lwe_platform::process_stats(pid);
        last = Sample {
            drops: frame_drops,
            rss_bytes: stats.map(|stats| stats.working_set_bytes),
            private_bytes: stats.map(|stats| stats.private_working_set_bytes),
            cpu_time: stats.map(|stats| stats.cpu_time),
        };
        if let Some(bytes) = last.private_bytes {
            private_mb.push(bytes as f64 / (1024.0 * 1024.0));
        }
        samples += 1;

        // One progress line every 10 s keeps a 10-minute run readable.
        if started.elapsed() >= next_print {
            println!(
                "t={:>5.1}s attached={attached} drops={} rss={} private={} cpu={}",
                started.elapsed().as_secs_f64(),
                last.drops - baseline.drops,
                format_mb(last.rss_bytes),
                format_mb(last.private_bytes),
                format_cpu_share(baseline.cpu_time, last.cpu_time, started.elapsed()),
            );
            next_print = started.elapsed() + Duration::from_secs(10);
        }
    }

    let elapsed = started.elapsed();
    let expected = elapsed.as_secs_f64() * args.fps;
    let drops = last.drops - baseline.drops;
    let drop_percent = drops as f64 / expected.max(1.0) * 100.0;
    let cpu_percent = cpu_share(baseline.cpu_time, last.cpu_time, elapsed);
    private_mb.sort_by(f64::total_cmp);
    let median_private = private_mb.get(private_mb.len() / 2).copied();
    let peak_private = private_mb.last().copied();

    println!();
    println!(
        "sampled:   {:.1}s in {samples} samples",
        elapsed.as_secs_f64()
    );
    println!(
        "frames:    {expected:.0} expected, {drops} dropped ({drop_percent:.2}%, max {MAX_DROP_PERCENT}%)"
    );
    println!(
        "cpu:       {} (NFR-2 max {MAX_CPU_PERCENT}% of one core)",
        match cpu_percent {
            Some(percent) => format!("{percent:.1}%"),
            None => "unavailable".to_owned(),
        }
    );
    println!(
        "private:   median {} peak {} (NFR-4 max {MAX_PRIVATE_WORKING_SET_MB} MB)",
        format_mb(median_private.map(|mb| (mb * 1024.0 * 1024.0) as u64)),
        format_mb(peak_private.map(|mb| (mb * 1024.0 * 1024.0) as u64)),
    );
    println!(
        "rss:       {} (working set, informational)",
        format_mb(last.rss_bytes),
    );

    let drop_ok = drop_percent <= MAX_DROP_PERCENT;
    let cpu_ok = cpu_percent.is_none_or(|percent| percent <= MAX_CPU_PERCENT);
    let private_ok = peak_private.is_none_or(|mb| mb <= MAX_PRIVATE_WORKING_SET_MB);
    let passed = drop_ok && cpu_ok && private_ok;
    println!(
        "verdict:   {}{}{}{}",
        if passed { "PASS" } else { "FAIL" },
        if drop_ok { "" } else { " (frame drops)" },
        if cpu_ok { "" } else { " (cpu)" },
        if private_ok { "" } else { " (private)" },
    );
    Ok(passed)
}

// ---------------------------------------------------------------------------
// gpu: NFR-3 — GPU time per frame of the attached content
// ---------------------------------------------------------------------------

fn run_gpu(args: &Args) -> anyhow::Result<()> {
    let duration = parse_duration(&args.duration)?;
    let interval = parse_duration(&args.interval)?;
    if interval.is_zero() || duration.is_zero() {
        bail!("--duration and --interval must be greater than zero");
    }
    if !args.max_gpu_ms.is_finite() || args.max_gpu_ms <= 0.0 {
        bail!("--max-gpu-ms must be greater than zero");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building the tokio runtime")?;
    let passed = runtime.block_on(sample_gpu(args, duration, interval))?;
    if !passed {
        std::process::exit(1);
    }
    Ok(())
}

/// Sample the daemon's own GPU frame timing (NFR-3).
///
/// The timestamps come from the renderer (one draw bracketed by two timestamp
/// queries), so this measures the GPU executing our frame, not the CPU cost of
/// submitting it — that is what `video` and `gradient` cover.
async fn sample_gpu(args: &Args, duration: Duration, interval: Duration) -> anyhow::Result<bool> {
    let Payload::Pong { pid, version, .. } = send(1, Command::Ping).await? else {
        bail!("lwed answered `ping` with an unexpected payload");
    };
    println!("lwe-bench: lwed {version} (pid {pid}), GPU frame sample");

    let Payload::Status { attached, .. } = send(2, Command::Status).await? else {
        bail!("lwed answered `status` with an unexpected payload");
    };
    if attached == 0 {
        bail!(
            "no monitor is rendering GPU content; assign a video or shader first \
             (`lwe set video:<file> --all`)"
        );
    }

    // The first measurement needs a few frames to land, and the timer reads one
    // back every other frame at worst.
    let mut average = None;
    let mut worst = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let Payload::Status {
            gpu_frame_ms,
            gpu_frame_max_ms,
            ..
        } = send(3, Command::Status).await?
        else {
            bail!("lwed answered `status` with an unexpected payload");
        };
        if gpu_frame_ms.is_some() {
            average = gpu_frame_ms;
            worst = gpu_frame_max_ms;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let Some(first) = average else {
        bail!(
            "lwed reported no GPU frame time within 5s; the device may not support \
             timestamp queries"
        );
    };
    println!("gpu/frame: {first:.2} ms (initial)");
    println!("bound:     {:.2} ms per frame (NFR-3)", args.max_gpu_ms);

    let started = Instant::now();
    let mut samples = 0u32;
    let mut next_print = Duration::ZERO;
    let mut averages: Vec<f64> = Vec::new();
    let mut worst_observed = f64::from(worst.unwrap_or(first));

    while started.elapsed() < duration {
        tokio::time::sleep(interval).await;
        let Payload::Status {
            gpu_frame_ms,
            gpu_frame_max_ms,
            ..
        } = send(10 + u64::from(samples), Command::Status).await?
        else {
            bail!("lwed answered `status` with an unexpected payload");
        };
        let Some(ms) = gpu_frame_ms else {
            // The content stopped (paused, monitor lost); keep the samples
            // taken so far rather than reporting a fabricated 0 ms.
            continue;
        };
        averages.push(f64::from(ms));
        if let Some(worst) = gpu_frame_max_ms {
            worst_observed = worst_observed.max(f64::from(worst));
        }
        samples += 1;

        if started.elapsed() >= next_print {
            println!(
                "t={:>5.1}s gpu={ms:.2} ms avg, {:.2} ms worst so far",
                started.elapsed().as_secs_f64(),
                worst_observed,
            );
            next_print = started.elapsed() + Duration::from_secs(10);
        }
    }

    if averages.is_empty() {
        bail!("no GPU frame time was reported during the sample window");
    }
    averages.sort_by(f64::total_cmp);
    let median = averages[averages.len() / 2];

    println!();
    println!(
        "sampled:   {:.1}s in {samples} samples",
        started.elapsed().as_secs_f64()
    );
    println!("gpu:       median {median:.2} ms average, {worst_observed:.2} ms worst frame");
    println!("bound:     {:.2} ms per frame (NFR-3)", args.max_gpu_ms);

    let passed = within_nfr3(median, args.max_gpu_ms);
    if passed && worst_observed > args.max_gpu_ms {
        println!(
            "note:      one frame took {worst_observed:.2} ms; NFR-3 gates the \
             steady state, not a single hitch"
        );
    }
    println!("verdict:   {}", if passed { "PASS" } else { "FAIL (gpu)" });
    Ok(passed)
}

// ---------------------------------------------------------------------------
// idle: NFR-1 — CPU of a daemon showing a still image
// ---------------------------------------------------------------------------

fn run_idle(args: &Args) -> anyhow::Result<()> {
    let duration = parse_duration(&args.duration)?;
    let interval = parse_duration(&args.interval)?;
    if interval.is_zero() || duration.is_zero() {
        bail!("--duration and --interval must be greater than zero");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building the tokio runtime")?;
    let passed = runtime.block_on(sample_idle(args, duration, interval))?;
    if !passed {
        std::process::exit(1);
    }
    Ok(())
}

/// Sample a daemon that has a still image on screen (NFR-1).
///
/// A still image is handed to the OS desktop wallpaper and the daemon releases
/// its GPU device (ADR-0007), so only the idle loop is left to measure. After
/// the setup calls the sampler sends no IPC traffic on purpose: polling `status`
/// every interval would add work the idle daemon does not otherwise do.
async fn sample_idle(args: &Args, duration: Duration, interval: Duration) -> anyhow::Result<bool> {
    let Payload::Pong { pid, version, .. } = send(1, Command::Ping).await? else {
        bail!("lwed answered `ping` with an unexpected payload");
    };
    println!("lwe-bench: lwed {version} (pid {pid}), idle sample");

    if let Some(file) = &args.file {
        let path =
            std::path::absolute(file).with_context(|| format!("resolving `{}`", file.display()))?;
        let spec = WallpaperSpec::from_str(&format!("image:{}", path.display()))
            .context("building an image wallpaper spec")?;
        send(
            2,
            Command::SetWallpaper {
                monitor: None,
                all: true,
                spec,
                fit: None,
            },
        )
        .await?;
        println!("assigned:  {} (image)", path.display());
        // Let the daemon write the cache PNG, hand it to the desktop, and drop
        // its GPU device before the baseline is taken.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    let Payload::Status {
        assignments,
        attached,
        ..
    } = send(3, Command::Status).await?
    else {
        bail!("lwed answered `status` with an unexpected payload");
    };
    if assignments == 0 {
        bail!("no wallpaper is assigned; pass --file <image> or run `lwe set image:<file> --all`");
    }
    if attached > 0 {
        bail!(
            "{attached} monitor(s) still have a GPU surface attached; idle needs a still image \
             (`lwe set image:<file> --all`)"
        );
    }

    let started = Instant::now();
    let Some(baseline) = lwe_platform::process_stats(pid) else {
        bail!("cannot read process stats for pid {pid}");
    };

    let mut last = baseline;
    let mut samples = 0u32;
    let mut next_print = Duration::ZERO;
    let mut private_mb: Vec<f64> = Vec::new();

    while started.elapsed() < duration {
        tokio::time::sleep(interval).await;
        if let Some(stats) = lwe_platform::process_stats(pid) {
            last = stats;
        }
        private_mb.push(last.private_working_set_bytes as f64 / (1024.0 * 1024.0));
        samples += 1;

        if started.elapsed() >= next_print {
            println!(
                "t={:>5.1}s private={} cpu={}",
                started.elapsed().as_secs_f64(),
                format_mb(Some(last.private_working_set_bytes)),
                format_cpu_share(
                    Some(baseline.cpu_time),
                    Some(last.cpu_time),
                    started.elapsed()
                ),
            );
            next_print = started.elapsed() + Duration::from_secs(10);
        }
    }

    let elapsed = started.elapsed();
    let Some(cpu_percent) = cpu_share(Some(baseline.cpu_time), Some(last.cpu_time), elapsed) else {
        bail!("no CPU time samples were taken");
    };
    private_mb.sort_by(f64::total_cmp);
    let median_private = private_mb.get(private_mb.len() / 2).copied();

    println!();
    println!(
        "sampled:   {:.1}s in {samples} samples",
        elapsed.as_secs_f64()
    );
    println!("cpu:       {cpu_percent:.2}% (NFR-1 max {MAX_IDLE_CPU_PERCENT}% of one core)");
    println!(
        "private:   median {} (NFR-4 max {MAX_PRIVATE_WORKING_SET_MB} MB, informational)",
        format_mb(median_private.map(|mb| (mb * 1024.0 * 1024.0) as u64)),
    );

    let passed = within_nfr1(cpu_percent);
    println!("verdict:   {}", if passed { "PASS" } else { "FAIL (cpu)" });
    Ok(passed)
}

/// NFR-1 gate: CPU time in the sample window as a share of one core.
fn within_nfr1(cpu_percent: f64) -> bool {
    cpu_percent <= MAX_IDLE_CPU_PERCENT
}

/// NFR-3 gate: median GPU time per frame against the bound for the content.
fn within_nfr3(median_ms: f64, max_ms: f64) -> bool {
    median_ms <= max_ms
}

fn format_mb(bytes: Option<u64>) -> String {
    match bytes {
        Some(bytes) => format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)),
        None => "unavailable".to_owned(),
    }
}

fn format_cpu_share(
    baseline: Option<Duration>,
    last: Option<Duration>,
    elapsed: Duration,
) -> String {
    match cpu_share(baseline, last, elapsed) {
        Some(percent) => format!("{percent:.1}%"),
        None => "unavailable".to_owned(),
    }
}

/// CPU time in the window as a share of one core.
fn cpu_share(baseline: Option<Duration>, last: Option<Duration>, elapsed: Duration) -> Option<f64> {
    let used = last?.saturating_sub(baseline?);
    let wall = elapsed.as_secs_f64();
    (wall > 0.0).then(|| used.as_secs_f64() / wall * 100.0)
}

async fn send(id: u64, command: Command) -> anyhow::Result<Payload> {
    let response = transport::call(&Request { id, command })
        .await
        .with_context(|| format!("talking to lwed over {}", transport::endpoint_description()))?;
    if !response.ok {
        bail!(
            "lwed refused the request: {}",
            response.error.unwrap_or_else(|| "unknown error".to_owned())
        );
    }
    response.payload.context("lwed sent no payload")
}

// ---------------------------------------------------------------------------
// parsing helpers
// ---------------------------------------------------------------------------

fn parse_size(value: &str) -> anyhow::Result<(u32, u32)> {
    let (width, height) = value
        .split_once('x')
        .with_context(|| format!("invalid size `{value}`; expected WIDTHxHEIGHT"))?;
    let width: u32 = width
        .trim()
        .parse()
        .with_context(|| format!("invalid width in `{value}`"))?;
    let height: u32 = height
        .trim()
        .parse()
        .with_context(|| format!("invalid height in `{value}`"))?;
    if width == 0 || height == 0 {
        bail!("size components must be greater than zero");
    }
    Ok((width, height))
}

/// `30s`, `10m`, `1h`, or plain seconds.
fn parse_duration(value: &str) -> anyhow::Result<Duration> {
    let value = value.trim();
    let (digits, unit) = if let Some(rest) = value.strip_suffix('h') {
        (rest, 3600.0)
    } else if let Some(rest) = value.strip_suffix('m') {
        (rest, 60.0)
    } else if let Some(rest) = value.strip_suffix('s') {
        (rest, 1.0)
    } else {
        (value, 1.0)
    };
    let amount: f64 = digits.trim().parse().with_context(|| {
        format!("invalid duration `{value}`; expected e.g. `30s`, `10m`, or `1h`")
    })?;
    if amount.is_nan() || amount < 0.0 {
        bail!("duration `{value}` must not be negative");
    }
    Ok(Duration::from_secs_f64(amount * unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr1_gate_accepts_two_percent_of_one_core() {
        assert!(within_nfr1(0.0));
        assert!(within_nfr1(MAX_IDLE_CPU_PERCENT));
        assert!(!within_nfr1(MAX_IDLE_CPU_PERCENT + 0.01));
    }

    #[test]
    fn nfr3_gate_compares_against_the_content_bound() {
        // NFR-3 has two bounds: 4 ms for 1080p video, 2 ms for a simple shader.
        const MAX_GPU_MS_SHADER: f64 = 2.0;
        assert!(within_nfr3(0.0, MAX_GPU_MS_VIDEO));
        assert!(within_nfr3(MAX_GPU_MS_VIDEO, MAX_GPU_MS_VIDEO));
        assert!(!within_nfr3(MAX_GPU_MS_VIDEO + 0.01, MAX_GPU_MS_VIDEO));
        // A frame that fits the video bound may still miss the shader one.
        assert!(within_nfr3(3.0, MAX_GPU_MS_VIDEO));
        assert!(!within_nfr3(3.0, MAX_GPU_MS_SHADER));
    }
}
