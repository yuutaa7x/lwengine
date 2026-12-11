//! `lwe-bench` — minimal performance harness.
//!
//! M0 scenario: offscreen gradient. Measures CPU-side frame encoding and
//! submission cost, not GPU execution time. Broader scenarios arrive with the
//! media pipeline (M2).

use std::time::Instant;

use anyhow::{Context as _, bail};
use clap::Parser;
use lwe_render::{Gpu, Gradient, Offscreen};

#[derive(Debug, Parser)]
#[command(name = "lwe-bench", version, about = "LWEngine benchmarks")]
struct Args {
    /// Number of measured frames.
    #[arg(long, default_value_t = 300)]
    frames: u32,

    /// Target size as WIDTHxHEIGHT.
    #[arg(long, default_value = "1920x1080")]
    size: String,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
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
