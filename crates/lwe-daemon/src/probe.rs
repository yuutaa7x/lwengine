//! Developer probe: run one wallaper attach cycle and print the process
//! working set at each step.
//!
//! Used to find where `lwed` spends memory on the GPU path (NFR-4). The same
//! `Renderer` in a small test binary stays below 140 MB, while the daemon
//! reaches ~280 MB before the first frame, so this probe runs the identical
//! steps inside the daemon binary. Run it with:
//!
//! ```text
//! lwed --probe-attach            # steps on the main thread
//! lwed --probe-attach thread     # steps on a worker thread (like the daemon)
//! lwed --probe-attach window     # only create the wallpaper window
//! ```
//!
//! It creates a real wallpaper window and a GPU surface, so it needs a running
//! desktop shell. It never binds the IPC endpoint.

use std::time::{Duration, Instant};

use anyhow::Context as _;
use lwe_platform::{detect, process_working_set_bytes};
use lwe_render::{Renderer, builtin_shader};

/// How long the probe presents frames before it reports the steady state.
const PRESENT_FOR: Duration = Duration::from_secs(6);

/// Which step set to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Whole cycle on the calling thread.
    Main,
    /// Whole cycle on a spawned thread, the way the daemon runs it.
    Thread,
    /// Only create and destroy the wallpaper window (no GPU).
    Window,
    /// Shrink the wallpaper window to 640x480 before attaching the GPU.
    Small,
    /// `main`, but with the daemon's logging stack running (handled in `main`,
    /// which initializes logging and then calls [`Mode::Main`]).
    Logged,
}

impl Mode {
    /// Parse the value of `--probe-attach`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "main" | "" => Some(Self::Main),
            "thread" => Some(Self::Thread),
            "window" => Some(Self::Window),
            "small" => Some(Self::Small),
            "logged" => Some(Self::Logged),
            _ => None,
        }
    }
}

/// Run the probe and print one line per step.
pub fn run(mode: Mode) -> anyhow::Result<()> {
    if mode == Mode::Thread {
        let handle = std::thread::Builder::new()
            .name("lwe-render".to_owned())
            .spawn(move || cycle(mode))
            .context("spawning the probe thread")?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("probe thread panicked"))??;
        return Ok(());
    }
    cycle(mode)
}

fn cycle(mode: Mode) -> anyhow::Result<()> {
    step("start");

    let mut backend = detect().context("selecting a display backend")?;
    let monitor = backend
        .monitors()
        .context("enumerating monitors")?
        .into_iter()
        .next()
        .context("no monitor to attach to")?;
    let handle = backend
        .create_surface(&monitor.id)
        .context("creating the wallpaper window")?;
    step("wallpaper window");

    if mode == Mode::Window {
        backend.destroy_surface(handle)?;
        step("window destroyed");
        return Ok(());
    }

    if mode == Mode::Small {
        backend
            .resize_surface(handle, (640, 480))
            .context("resizing the wallpaper window")?;
        step("window resized to 640x480");
    }

    let mut renderer = Renderer::new(&[]).context("creating the renderer")?;
    step("renderer (no device)");

    let window = backend
        .native_window(handle)
        .context("backend returned no window handle")?;
    renderer
        .attach(handle.0, window)
        .context("attaching the GPU surface")?;
    step("surface configured");

    let source = builtin_shader("plasma").context("no builtin plasma shader")?;
    renderer
        .set_shader(handle.0, source)
        .context("uploading the shader")?;
    step("shader uploaded");

    let started = Instant::now();
    let mut frames = 0u32;
    while started.elapsed() < PRESENT_FOR {
        renderer.render_all();
        frames += 1;
        std::thread::sleep(Duration::from_millis(16));
    }
    step(&format!("after {frames} frames"));
    println!("adapter: {:?}", renderer.adapter_info());

    renderer.detach_all();
    backend.destroy_surface(handle)?;
    drop(renderer);
    step("released");
    Ok(())
}

fn step(label: &str) {
    let elapsed = STARTED.get_or_init(Instant::now).elapsed();
    match process_working_set_bytes() {
        Some(bytes) => println!(
            "[probe] +{:>6.3}s {label:<22} {:>7.1} MB",
            elapsed.as_secs_f64(),
            bytes as f64 / (1024.0 * 1024.0)
        ),
        None => println!(
            "[probe] +{:>6.3}s {label:<22} (working set unavailable)",
            elapsed.as_secs_f64()
        ),
    }
}

static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
