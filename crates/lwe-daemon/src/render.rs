//! Daemon render thread.
//!
//! Ownership model:
//!
//! * the **render thread** owns the platform backend and the wgpu renderer;
//! * a **loader thread** resolves and decodes wallpaper files;
//! * the **IPC tasks** only mutate the config file and queue commands.
//!
//! Decoding and filesystem work never run between two presents (INV-5): the
//! loader sends [`Command::Apply`] back once a wallpaper is ready.
//!
//! Win32 windows are thread-affine, so the backend is created inside this
//! thread and never leaves it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use lwe_core::assignment;
use lwe_core::config::{Config, Fit, HwDecode, WallpaperSource, WallpaperSpec};
use lwe_core::monitor::MonitorId;
use lwe_core::resolve::resolve_locator;
use lwe_media::image::load_image_capped;
use lwe_media::video::{self, HwAccel, VideoDecoder, VideoFrame, VideoInfo};
use lwe_platform::{DisplayBackend, DisplayEvent, MonitorInfo, SurfaceHandle};
use lwe_render::{Nv12Planes, Renderer, builtin_shader};

/// A wallpaper decoded and ready for the GPU.
#[derive(Debug)]
pub enum Loaded {
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Shader {
        source: String,
        /// Source file, when the shader came from disk (needed for hot-reload).
        path: Option<PathBuf>,
    },
    /// A video is described by its probe result; frames stream in later.
    Video { path: PathBuf, info: VideoInfo },
}

/// Work items for the loader thread.
#[derive(Debug, Clone)]
pub struct LoadJob {
    pub targets: Vec<MonitorId>,
    pub spec: WallpaperSpec,
    pub fit: Fit,
    pub library: Vec<PathBuf>,
    pub config_dir: PathBuf,
    /// Effective `[media] max_height` for this monitor (FR-2.9).
    pub max_height: u32,
    /// Whether the GPU decoder may be used for this load.
    pub hw_decode: HwDecode,
}

/// Messages handled by the render thread.
#[derive(Debug)]
pub enum Command {
    /// The config changed; re-resolve every monitor's assignment.
    Config(Box<Config>),
    /// A wallpaper finished loading.
    Apply {
        targets: Vec<MonitorId>,
        spec: WallpaperSpec,
        fit: Fit,
        loaded: Loaded,
    },
    /// A wallpaper could not be loaded; keep the previous content.
    LoadFailed {
        targets: Vec<MonitorId>,
        spec: WallpaperSpec,
        error: String,
    },
    /// Pause or resume rendering without touching the config.
    SetPaused(bool),
    Shutdown,
}

/// What `lwe status` reports about the renderer.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub monitors: Vec<lwe_platform::MonitorInfo>,
    pub backend: String,
    pub paused: bool,
    /// Monitors with a resolved wallpaper assignment.
    pub assignments: usize,
    /// Monitors whose GPU surface exists and has content.
    pub attached: usize,
    /// Number of decoded video frames dropped because a newer frame arrived
    /// before the previous one was presented (drop-oldest backlog).
    pub frame_drops: u64,
    /// Set when the render thread could not start.
    pub renderer_error: Option<String>,
}

/// Start the loader thread; it decodes and reports back through `commands`.
pub fn spawn_loader(loads: Receiver<LoadJob>, commands: Sender<Command>) {
    std::thread::Builder::new()
        .name("lwe-loader".to_owned())
        .spawn(move || {
            while let Ok(job) = loads.recv() {
                let message = match load(&job) {
                    Ok(loaded) => Command::Apply {
                        targets: job.targets.clone(),
                        spec: job.spec.clone(),
                        fit: job.fit,
                        loaded,
                    },
                    Err(error) => Command::LoadFailed {
                        targets: job.targets.clone(),
                        spec: job.spec.clone(),
                        error,
                    },
                };
                if commands.send(message).is_err() {
                    break;
                }
            }
        })
        .expect("the loader thread must start");
}

fn load(job: &LoadJob) -> Result<Loaded, String> {
    match job.spec.source() {
        WallpaperSource::Shader => {
            if let Some(source) = builtin_shader(job.spec.locator()) {
                return Ok(Loaded::Shader {
                    source: source.to_owned(),
                    path: None,
                });
            }
            let path = resolve_locator(&job.spec, &job.library, &job.config_dir)
                .map_err(|error| error.to_string())?;
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("reading {}: {error}", path.display()))?;
            Ok(Loaded::Shader {
                source,
                path: Some(path),
            })
        }
        WallpaperSource::Image => {
            let path = resolve_locator(&job.spec, &job.library, &job.config_dir)
                .map_err(|error| error.to_string())?;
            let frame =
                load_image_capped(&path, job.max_height).map_err(|error| error.to_string())?;
            Ok(Loaded::Image {
                width: frame.width,
                height: frame.height,
                rgba: frame.rgba,
            })
        }
        WallpaperSource::Video => {
            let path = resolve_locator(&job.spec, &job.library, &job.config_dir)
                .map_err(|error| error.to_string())?;
            let hw = match job.hw_decode {
                HwDecode::Auto => HwAccel::Auto,
                HwDecode::Off => HwAccel::Off,
            };
            let info =
                video::probe(&path, job.max_height, hw).map_err(|error| error.to_string())?;
            Ok(Loaded::Video { path, info })
        }
    }
}

/// Effective decode cap: the configured value, or the monitor height for `0`.
fn media_cap(config: &Config, monitor: &MonitorInfo) -> u32 {
    if config.media.max_height == 0 {
        monitor.size_px.1.max(1)
    } else {
        config.media.max_height
    }
}

/// Sleep until the next frame is due, keeping the schedule drift-free.
///
/// Blocking here is what keeps `ffmpeg` at the source frame rate: the child
/// stops decoding once the pipe is full.
fn pace(next_due: &mut Instant, interval: Duration) {
    let now = Instant::now();
    if *next_due > now {
        std::thread::sleep(*next_due - now);
    }
    *next_due = (*next_due).max(Instant::now()) + interval;
}

/// One monitor's video: a worker that decodes, and the pacing state.
struct VideoPlayback {
    frames: Option<Receiver<VideoFrame>>,
    /// Plane buffers handed back to the worker after upload (no per-frame alloc).
    recycle: Sender<(Vec<u8>, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    interval: Duration,
    next_due: Instant,
}

impl VideoPlayback {
    /// Start (or restart) decoding `path` on a worker thread.
    fn spawn(monitor: &MonitorId, path: PathBuf, info: VideoInfo) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<VideoFrame>(2);
        let (recycle, recycled) = mpsc::channel::<(Vec<u8>, Vec<u8>)>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_monitor = monitor.clone();
        let fps = if info.fps > 0.0 { info.fps } else { 30.0 };
        let interval = Duration::from_secs_f64(1.0 / fps);
        let worker = std::thread::Builder::new()
            .name(format!("lwe-video-{monitor}"))
            .spawn(move || {
                let mut pool: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                let mut next_due = Instant::now();
                while !worker_stop.load(Ordering::Relaxed) {
                    let mut decoder = match VideoDecoder::open(&path, &info) {
                        Ok(decoder) => decoder,
                        Err(error) => {
                            tracing::warn!(monitor = %worker_monitor, %error, "cannot start video decoder");
                            return;
                        }
                    };
                    loop {
                        if worker_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        while let Ok(buffers) = recycled.try_recv() {
                            if pool.len() < 4 {
                                pool.push(buffers);
                            }
                        }
                        let (luma, chroma) = match pool.pop() {
                            Some((luma, chroma)) => (Some(luma), Some(chroma)),
                            None => (None, None),
                        };
                        match decoder.next_frame_with(luma, chroma) {
                            Ok(Some(frame)) => {
                                // Pace to the source rate. Without this the pipe
                                // drains as fast as the CPU allows, so `ffmpeg`
                                // decodes ahead of playback and only wastes power.
                                pace(&mut next_due, interval);
                                if worker_stop.load(Ordering::Relaxed) {
                                    return;
                                }
                                // A full channel blocks the worker, so a slow
                                // render thread also slows decoding down.
                                if sender.send(frame).is_err() {
                                    return;
                                }
                            }
                            // End of stream: reopen for a seamless loop.
                            Ok(None) => break,
                            Err(error) => {
                                tracing::warn!(monitor = %worker_monitor, %error, "video decode failed");
                                return;
                            }
                        }
                    }
                }
            })
            .expect("the video worker thread must start");
        Self {
            frames: Some(receiver),
            recycle,
            stop,
            worker: Some(worker),
            interval,
            next_due: Instant::now(),
        }
    }

    /// Newest decoded frame, discarding older backlog.
    ///
    /// The planes of a skipped frame go back to the decoder, so a backlog
    /// costs no allocations later. Returns the number of frames dropped.
    fn drain_latest(&self) -> (Option<VideoFrame>, u64) {
        let Some(receiver) = self.frames.as_ref() else {
            return (None, 0);
        };
        let mut latest = None;
        let mut dropped = 0u64;
        while let Ok(frame) = receiver.try_recv() {
            if let Some(previous) = latest.replace(frame) {
                let _ = self.recycle.send((previous.luma, previous.chroma));
                dropped += 1;
            }
        }
        (latest, dropped)
    }
}

impl Drop for VideoPlayback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Dropping the receiver unblocks a worker waiting to send.
        self.frames.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Run the render loop. Blocks until [`Command::Shutdown`].
pub fn run(
    config: Config,
    config_path: PathBuf,
    commands: Receiver<Command>,
    loads: Sender<LoadJob>,
    snapshot: Arc<Mutex<Snapshot>>,
) -> Result<(), String> {
    let config_dir = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let backend = lwe_platform::detect().map_err(|error| error.to_string())?;
    tracing::info!(backend = backend.name(), "render backend ready");

    let mut state = State {
        backend,
        renderer: Renderer::new(&[]).map_err(|error| error.to_string())?,
        config,
        config_dir,
        commands,
        loads,
        snapshot,
        attached: BTreeMap::new(),
        frame_drops: 0,
        cache: HashMap::new(),
        videos: HashMap::new(),
        shader_files: HashMap::new(),
        paused: false,
        last_hot_reload: Instant::now(),
        last_publish: Instant::now(),
        next_frame: Instant::now(),
        attach_retry_at: Instant::now(),
        attach_backoff: ATTACH_BACKOFF_MIN,
        frame_budget: Duration::from_millis(16),
    };

    state.frame_budget = frame_budget(&state.config);
    state.attach_pending();
    state.publish();
    state.reload_assignments();

    loop {
        match state.commands.try_recv() {
            Ok(Command::Shutdown) => break,
            Ok(command) => state.handle(command),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
        }

        state.poll_platform();
        state.retry_attach();
        state.tick_videos();
        if !state.paused {
            state.renderer.render_all();
        }
        state.hot_reload();

        if state.last_publish.elapsed() >= Duration::from_millis(500) {
            state.publish();
        }

        state.next_frame += state.frame_budget;
        let now = Instant::now();
        if state.next_frame > now {
            std::thread::sleep(state.next_frame - now);
        } else {
            state.next_frame = now;
        }
    }

    state.renderer.detach_all();
    for (_, handle) in std::mem::take(&mut state.attached) {
        let _ = state.backend.destroy_surface(handle);
    }
    state.publish();
    tracing::info!("render thread stopped");
    Ok(())
}

/// Attach retry backoff bounds. The desktop host usually appears within a
/// second of a shell restart, so the first retries stay fast.
const ATTACH_BACKOFF_MIN: Duration = Duration::from_millis(250);
const ATTACH_BACKOFF_MAX: Duration = Duration::from_secs(2);

fn frame_budget(config: &Config) -> Duration {
    let fps = config.general.fps_cap.clamp(1, 240);
    Duration::from_secs_f64(1.0 / f64::from(fps))
}

struct State {
    backend: Box<dyn DisplayBackend>,
    renderer: Renderer,
    config: Config,
    config_dir: PathBuf,
    commands: Receiver<Command>,
    loads: Sender<LoadJob>,
    snapshot: Arc<Mutex<Snapshot>>,
    attached: BTreeMap<MonitorId, SurfaceHandle>,
    /// Decoded frames discarded by the drop-oldest policy (NFR-3).
    frame_drops: u64,
    cache: HashMap<MonitorId, Cached>,
    videos: HashMap<MonitorId, VideoPlayback>,
    shader_files: HashMap<MonitorId, (PathBuf, SystemTime)>,
    paused: bool,
    last_hot_reload: Instant,
    last_publish: Instant,
    next_frame: Instant,
    /// When the next attach attempt may run after a failure.
    attach_retry_at: Instant,
    attach_backoff: Duration,
    frame_budget: Duration,
}

struct Cached {
    spec: WallpaperSpec,
    fit: Fit,
    loaded: Arc<Loaded>,
}

impl State {
    fn handle(&mut self, command: Command) {
        match command {
            Command::Config(config) => {
                if config.general.fps_cap != self.config.general.fps_cap {
                    self.frame_budget = frame_budget(&config);
                }
                self.config = *config;
                self.reload_assignments();
            }
            Command::Apply {
                targets,
                spec,
                fit,
                loaded,
            } => {
                let loaded = Arc::new(loaded);
                for monitor in targets {
                    // Any new content replaces a running video.
                    self.videos.remove(&monitor);
                    if let Loaded::Video { path, info } = loaded.as_ref() {
                        self.videos.insert(
                            monitor.clone(),
                            VideoPlayback::spawn(&monitor, path.clone(), info.clone()),
                        );
                        tracing::info!(
                            monitor = %monitor,
                            size = ?(info.width, info.height),
                            fps = info.fps,
                            hwaccel = info.hwaccel.unwrap_or("software"),
                            "video started"
                        );
                    }
                    if let Loaded::Shader {
                        path: Some(path), ..
                    } = loaded.as_ref()
                    {
                        let stamp = std::fs::metadata(path)
                            .and_then(|meta| meta.modified())
                            .unwrap_or(SystemTime::UNIX_EPOCH);
                        self.shader_files
                            .insert(monitor.clone(), (path.clone(), stamp));
                    }
                    self.cache.insert(
                        monitor.clone(),
                        Cached {
                            spec: spec.clone(),
                            fit,
                            loaded: Arc::clone(&loaded),
                        },
                    );
                    self.upload(&monitor);
                    tracing::info!(monitor = %monitor, wallpaper = %spec, "wallpaper applied");
                }
            }
            Command::LoadFailed {
                targets,
                spec,
                error,
            } => {
                for monitor in targets {
                    tracing::warn!(monitor = %monitor, wallpaper = %spec, %error, "wallpaper failed to load");
                }
            }
            Command::SetPaused(paused) => {
                self.paused = paused;
                tracing::info!(paused, "rendering state changed");
            }
            Command::Shutdown => {}
        }
        self.publish();
    }

    /// Re-resolve assignments after a config change or a monitor change.
    fn reload_assignments(&mut self) {
        let monitors = match self.backend.monitors() {
            Ok(monitors) => monitors,
            Err(error) => {
                tracing::warn!(%error, "failed to enumerate monitors");
                return;
            }
        };
        let connected: Vec<MonitorId> = monitors.iter().map(|m| m.id.clone()).collect();

        self.cache.retain(|monitor, _| connected.contains(monitor));
        self.shader_files
            .retain(|monitor, _| connected.contains(monitor));

        for monitor in monitors {
            let Some(assignment) = assignment::resolve(&self.config, &monitor.id) else {
                // Explicit opt-out or nothing configured: stop showing content.
                if self.cache.remove(&monitor.id).is_some() {
                    if let Some(handle) = self.attached.get(&monitor.id) {
                        self.renderer.clear(handle.0);
                    }
                    self.shader_files.remove(&monitor.id);
                }
                self.videos.remove(&monitor.id);
                continue;
            };

            let unchanged = self.cache.get(&monitor.id).is_some_and(|cached| {
                cached.spec == assignment.spec && cached.fit == assignment.fit
            });
            if unchanged {
                continue;
            }

            let job = LoadJob {
                targets: vec![monitor.id.clone()],
                spec: assignment.spec,
                fit: assignment.fit,
                library: self.config.general.library.clone(),
                config_dir: self.config_dir.clone(),
                max_height: media_cap(&self.config, &monitor),
                hw_decode: self.config.media.hw_decode,
            };
            if self.loads.send(job).is_err() {
                tracing::warn!("loader thread stopped; cannot apply wallpapers");
                return;
            }
        }
    }

    fn poll_platform(&mut self) {
        let events = match self.backend.poll_events() {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, "platform event polling failed");
                return;
            }
        };
        for event in events {
            match event {
                DisplayEvent::ShellRestarted => {
                    tracing::info!("re-attaching surfaces after a shell restart");
                    self.rebuild();
                }
                DisplayEvent::MonitorAdded(_) => {
                    self.attach_pending();
                }
                DisplayEvent::MonitorRemoved(monitor) => {
                    if let Some(handle) = self.attached.remove(&monitor) {
                        self.renderer.detach(handle.0);
                        let _ = self.backend.destroy_surface(handle);
                    }
                    self.cache.remove(&monitor);
                    self.videos.remove(&monitor);
                    self.shader_files.remove(&monitor);
                }
                DisplayEvent::MonitorChanged(monitor) => {
                    if let Some(handle) = self.attached.get(&monitor.id) {
                        if let Err(error) = self.renderer.resize(handle.0, monitor.size_px) {
                            tracing::warn!(monitor = %monitor.id, %error, "failed to resize");
                        }
                    } else {
                        self.attach_pending();
                    }
                }
                DisplayEvent::SessionLocked | DisplayEvent::SessionUnlocked => {}
                DisplayEvent::OcclusionChanged { .. } => {}
            }
        }
    }

    fn rebuild(&mut self) {
        self.renderer.detach_all();
        for (_, handle) in std::mem::take(&mut self.attached) {
            let _ = self.backend.destroy_surface(handle);
        }
        self.attach_pending();
    }

    /// Retry attaching monitors that have no surface yet.
    ///
    /// After a shell restart the desktop host can take a moment to appear, so a
    /// failed attach is retried with backoff instead of waiting for the next
    /// display event (which may never come).
    fn retry_attach(&mut self) {
        if Instant::now() < self.attach_retry_at {
            return;
        }
        let missing = match self.backend.monitors() {
            Ok(monitors) => monitors
                .iter()
                .any(|monitor| !self.attached.contains_key(&monitor.id)),
            Err(_) => false,
        };
        if !missing {
            return;
        }
        if self.attach_pending() {
            self.attach_backoff = ATTACH_BACKOFF_MIN;
            self.attach_retry_at = Instant::now();
        } else {
            self.attach_backoff = (self.attach_backoff * 2).min(ATTACH_BACKOFF_MAX);
            self.attach_retry_at = Instant::now() + self.attach_backoff;
            tracing::debug!(
                retry_in_ms = self.attach_backoff.as_millis(),
                "retrying surface attach"
            );
        }
    }

    /// Create any missing surfaces and re-upload cached content.
    ///
    /// Returns `true` when every monitor has a surface.
    fn attach_pending(&mut self) -> bool {
        let monitors = match self.backend.monitors() {
            Ok(monitors) => monitors,
            Err(error) => {
                tracing::warn!(%error, "failed to enumerate monitors");
                return false;
            }
        };
        let mut complete = true;
        for monitor in monitors {
            if let Some(handle) = self.attached.get(&monitor.id) {
                // Only touch the surface when the size really changed: a
                // configure on a window the shell just destroyed is a wgpu
                // validation error.
                if self.renderer.target_size(handle.0) != Some(monitor.size_px) {
                    let _ = self.renderer.resize(handle.0, monitor.size_px);
                }
                continue;
            }
            let handle = match self.backend.create_surface(&monitor.id) {
                Ok(handle) => handle,
                Err(error) => {
                    tracing::warn!(monitor = %monitor.id, %error, "cannot attach a surface yet");
                    complete = false;
                    continue;
                }
            };
            match self.backend.native_window(handle) {
                Some(window) => match self.renderer.attach(handle.0, window) {
                    Ok(()) => {
                        self.attached.insert(monitor.id.clone(), handle);
                        let _ = self.renderer.resize(handle.0, monitor.size_px);
                        // Attaching can force the renderer onto another adapter,
                        // which drops content already applied to other monitors.
                        let targets: Vec<MonitorId> = self.attached.keys().cloned().collect();
                        for target in targets {
                            self.upload(&target);
                        }
                        tracing::info!(monitor = %monitor.id, "surface attached");
                    }
                    Err(error) => {
                        tracing::warn!(monitor = %monitor.id, %error, "failed to create a GPU surface");
                        let _ = self.backend.destroy_surface(handle);
                        complete = false;
                    }
                },
                // Headless backend: keep the handle for bookkeeping but there
                // is no GPU surface to draw into.
                None => {
                    self.attached.insert(monitor.id.clone(), handle);
                }
            }
        }
        complete
    }

    fn upload(&mut self, monitor: &MonitorId) {
        let Some(handle) = self.attached.get(monitor).copied() else {
            return;
        };
        let Some(cached) = self.cache.get(monitor) else {
            return;
        };
        let result = match cached.loaded.as_ref() {
            Loaded::Image {
                width,
                height,
                rgba,
            } => self
                .renderer
                .set_image(handle.0, (*width, *height), rgba, cached.fit),
            Loaded::Shader { source, .. } => self.renderer.set_shader(handle.0, source),
            // Frames arrive through `tick_videos`; nothing to upload yet.
            Loaded::Video { .. } => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(monitor = %monitor, %error, "failed to apply wallpaper");
        }
    }

    /// Upload due video frames, one per monitor per source interval.
    fn tick_videos(&mut self) {
        if self.videos.is_empty() {
            return;
        }
        let monitors: Vec<MonitorId> = self.videos.keys().cloned().collect();
        let mut ready: Vec<(MonitorId, VideoFrame)> = Vec::new();
        let now = Instant::now();
        for monitor in monitors {
            let Some(playback) = self.videos.get_mut(&monitor) else {
                continue;
            };
            if now < playback.next_due {
                continue;
            }
            let (drained, dropped) = playback.drain_latest();
            self.frame_drops += dropped;
            match drained {
                Some(frame) => {
                    // Stay on schedule; do not accumulate drift after a stall.
                    playback.next_due += playback.interval;
                    if playback.next_due < now {
                        playback.next_due = now + playback.interval;
                    }
                    ready.push((monitor, frame));
                }
                None => playback.next_due = now + Duration::from_millis(2),
            }
        }
        for (monitor, frame) in ready {
            let fit = self
                .cache
                .get(&monitor)
                .map(|cached| cached.fit)
                .unwrap_or(Fit::Cover);
            let VideoFrame {
                width,
                height,
                luma,
                chroma,
            } = frame;
            if let Some(handle) = self.attached.get(&monitor) {
                let planes = Nv12Planes {
                    size: (width, height),
                    luma: &luma,
                    chroma: &chroma,
                };
                if let Err(error) = self.renderer.update_video(handle.0, planes, fit) {
                    tracing::warn!(monitor = %monitor, %error, "failed to upload a video frame");
                }
            }
            // Give the planes back so the decoder does not allocate again.
            if let Some(playback) = self.videos.get(&monitor) {
                let _ = playback.recycle.send((luma, chroma));
            }
        }
    }

    /// Re-read shader files once a second so edits show up without a restart.
    fn hot_reload(&mut self) {
        if self.last_hot_reload.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_hot_reload = Instant::now();

        let mut changed = Vec::new();
        for (monitor, (path, stamp)) in &self.shader_files {
            let modified = std::fs::metadata(path).and_then(|meta| meta.modified());
            if let Ok(modified) = modified {
                if modified != *stamp {
                    tracing::info!(path = %path.display(), monitor = %monitor, "shader changed; reloading");
                    changed.push(monitor.clone());
                }
            }
        }
        for monitor in changed {
            let Some(cached) = self.cache.get(&monitor) else {
                continue;
            };
            let job = LoadJob {
                targets: vec![monitor.clone()],
                spec: cached.spec.clone(),
                fit: cached.fit,
                library: self.config.general.library.clone(),
                config_dir: self.config_dir.clone(),
                // Hot reload only re-reads shader files; the cap is irrelevant.
                max_height: self.config.media.max_height,
                hw_decode: self.config.media.hw_decode,
            };
            if self.loads.send(job).is_err() {
                return;
            }
        }
    }

    fn publish(&self) {
        let monitors = self.backend.monitors().unwrap_or_default();
        let assignments = monitors
            .iter()
            .filter(|monitor| assignment::resolve(&self.config, &monitor.id).is_some())
            .count();
        let attached = self
            .attached
            .values()
            .filter(|handle| self.renderer.has_target(handle.0))
            .count();
        let mut snapshot = match self.snapshot.lock() {
            Ok(snapshot) => snapshot,
            Err(poisoned) => poisoned.into_inner(),
        };
        *snapshot = Snapshot {
            monitors,
            backend: self.backend.name().to_owned(),
            paused: self.paused,
            assignments,
            attached,
            frame_drops: self.frame_drops,
            renderer_error: None,
        };
    }
}
