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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use lwe_core::assignment;
use lwe_core::config::{Config, Fit, HwDecode, PlaylistOrder, WallpaperSource, WallpaperSpec};
use lwe_core::monitor::MonitorId;
use lwe_core::policy::{self, PauseReason, PlaybackState, PowerPolicy};
use lwe_core::resolve::resolve_locator;
use lwe_media::image::load_image_capped;
use lwe_media::video::{self, HwAccel, VideoDecoder, VideoFrame, VideoInfo};
#[cfg(all(windows, feature = "video-ffmpeg"))]
use lwe_media::video::{SharedFrame, TextureFrame};
#[cfg(all(windows, feature = "video-ffmpeg"))]
use lwe_platform::VideoTextureFrame;
use lwe_platform::{DisplayBackend, DisplayEvent, MonitorInfo, SurfaceHandle, VideoNv12Frame};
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
    /// Cache directory used to extract `.lwe` packages (FR-2.5).
    pub cache_dir: PathBuf,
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
    /// Averaged GPU time per presented frame in milliseconds (NFR-3). `None`
    /// until the first sample lands and on devices without timestamp queries.
    pub gpu_frame_ms: Option<f32>,
    /// Slowest presented frame in milliseconds (NFR-3).
    pub gpu_frame_max_ms: Option<f32>,
    /// Process start to the first wallpaper on screen, in milliseconds (NFR-5).
    pub startup_ms: Option<f32>,
    /// Set when the render thread could not start.
    pub renderer_error: Option<String>,
    /// GPU adapter name reported by the backend (FR-5.4).
    pub adapter: Option<String>,
}

/// Wakes the render thread when a wallpaper load finishes.
///
/// The render loop sleeps until its next deadline — up to 100 ms when nothing
/// animates. Without this signal a finished load would wait for that deadline
/// before it is applied, which shows up directly as start-to-first-frame
/// latency (NFR-5). A condvar is used instead of polling more often so an idle
/// daemon keeps its long sleeps (NFR-1).
#[derive(Clone, Default)]
pub struct Waker {
    signal: Arc<(Mutex<bool>, Condvar)>,
}

impl Waker {
    /// Mark a wake as pending and wake a sleeping render thread.
    fn wake(&self) {
        let (lock, condvar) = &*self.signal;
        *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        condvar.notify_one();
    }

    /// Sleep until [`Self::wake`] is called or `timeout` elapses.
    fn wait(&self, timeout: Duration) {
        let (lock, condvar) = &*self.signal;
        let mut signalled = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*signalled {
            let result = condvar
                .wait_timeout(signalled, timeout)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            signalled = result.0;
        }
        *signalled = false;
    }
}

/// Start the loader thread; it decodes and reports back through `commands`.
pub fn spawn_loader(loads: Receiver<LoadJob>, commands: Sender<Command>, waker: Waker) {
    std::thread::Builder::new()
        .name("lwe-loader".to_owned())
        .spawn(move || {
            while let Ok(job) = loads.recv() {
                let started = Instant::now();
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
                tracing::debug!(
                    elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
                    spec = %job.spec,
                    "wallpaper loaded"
                );
                if commands.send(message).is_err() {
                    break;
                }
                // Apply now instead of on the loop's next deadline.
                waker.wake();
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
        WallpaperSource::Package => {
            let path = resolve_locator(&job.spec, &job.library, &job.config_dir)
                .map_err(|error| error.to_string())?;
            let package = lwe_media::package::extract(&path, &job.cache_dir)
                .map_err(|error| error.to_string())?;
            let entry = package.entry;
            match package.manifest.kind {
                lwe_media::package::PackageKind::Shader => {
                    let source = std::fs::read_to_string(&entry)
                        .map_err(|error| format!("reading {}: {error}", entry.display()))?;
                    Ok(Loaded::Shader {
                        source,
                        path: Some(entry),
                    })
                }
                lwe_media::package::PackageKind::Image => {
                    let frame = load_image_capped(&entry, job.max_height)
                        .map_err(|error| error.to_string())?;
                    Ok(Loaded::Image {
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                    })
                }
                lwe_media::package::PackageKind::Video => {
                    let hw = match job.hw_decode {
                        HwDecode::Auto => HwAccel::Auto,
                        HwDecode::Off => HwAccel::Off,
                    };
                    let info = video::probe(&entry, job.max_height, hw)
                        .map_err(|error| error.to_string())?;
                    Ok(Loaded::Video { path: entry, info })
                }
            }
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

/// Frames the decode worker may queue ahead of the render thread.
///
/// [`VideoPlayback::drain_latest`] only ever uploads the newest frame, so a
/// deeper queue is pure backlog: every slot holds a full NV12 frame (~3.1 MB of
/// luma + 1.6 MB of chroma at 1080p) and that frame is then thrown away. One
/// slot still keeps the render thread fed while the worker decodes the next one.
const FRAME_BACKLOG: usize = 1;

/// Kernel buffer for the frame pipe handed to `ffmpeg`.
///
/// One megabyte holds a third of a 1080p NV12 frame, so a frame crosses the
/// pipe in ~3 reads instead of ~60 (NFR-2). Playback latency is unaffected:
/// the pipe still holds less than one frame.
#[allow(dead_code)]
const FRAME_PIPE_BYTES: u32 = 1 << 20;

/// Plane pairs the worker keeps for reuse, so steady playback allocates nothing.
///
/// Two pairs cover the frame being decoded plus the one on its way back from the
/// render thread; a larger pool only adds resident NV12 frames.
const RECYCLED_PLANES: usize = 2;

/// A frame handed from the decode worker to the render thread.
#[derive(Debug)]
enum DecodedVideoFrame {
    Cpu(VideoFrame),
    #[cfg(all(windows, feature = "video-ffmpeg"))]
    Shared(SharedFrame),
    #[cfg(all(windows, feature = "video-ffmpeg"))]
    Texture(TextureFrame),
}
/// One monitor's video: a worker that decodes, and the pacing state.
struct VideoPlayback {
    frames: Option<Receiver<DecodedVideoFrame>>,
    /// Plane buffers handed back to the worker after upload (no per-frame alloc).
    recycle: Sender<(Vec<u8>, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    interval: Duration,
    next_due: Instant,
}

impl VideoPlayback {
    /// Start (or restart) decoding `path` on a worker thread.
    fn spawn(monitor: &MonitorId, path: PathBuf, info: VideoInfo, device: Option<isize>) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<DecodedVideoFrame>(FRAME_BACKLOG);
        let (recycle, recycled) = mpsc::channel::<(Vec<u8>, Vec<u8>)>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_monitor = monitor.clone();
        let _worker_device = device;
        let fps = if info.fps > 0.0 { info.fps } else { 30.0 };
        let interval = Duration::from_secs_f64(1.0 / fps);
        let worker = std::thread::Builder::new()
            .name(format!("lwe-video-{monitor}"))
            .spawn(move || {
                let mut pool: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                let mut next_due = Instant::now();

                while !worker_stop.load(Ordering::Relaxed) {
                    #[cfg(all(windows, feature = "video-ffmpeg"))]
                    {
                        let mut decode_info = info.clone();
                        // Use the shared-texture path only when our D3D12 device is
                        // available. Without it every HW frame is transferred to CPU,
                        // which costs more than software decode on the measured machine.
                        let mut shared_disabled = info.hwaccel != Some("d3d12va") || _worker_device.is_none();
                        let mut texture_disabled = decode_info.hwaccel != Some("d3d11va") || _worker_device.is_none();
                        tracing::debug!(_worker_device = ?_worker_device, shared_disabled, texture_disabled, "video worker start");

                        let mut decoder_exhausted = false;
                        'decode: loop {
                            let opened = VideoDecoder::open(&path, &decode_info, _worker_device);
                            let mut decoder = match opened {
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
                                    if pool.len() < RECYCLED_PLANES {
                                        pool.push(buffers);
                                    }
                                }
                                let (luma, chroma) = match pool.pop() {
                                    Some((luma, chroma)) => (Some(luma), Some(chroma)),
                                    None => (None, None),
                                };
                                tracing::debug!(monitor = %worker_monitor, shared_disabled, texture_disabled, hwaccel = ?info.hwaccel, "decode iteration");
                                let mut decoded_restart = false;
                                let decoded = {
                                    if decode_info.hwaccel == Some("d3d11va") && !texture_disabled && !decoder.external_device() {
                                        tracing::warn!(monitor = %worker_monitor, "d3d11va without external device; using CPU path");
                                        texture_disabled = true;
                                    }
                                    if decode_info.hwaccel == Some("d3d11va") && !texture_disabled {
                                        match decoder.next_texture_frame() {
                                            Ok(Some(tex)) => Some(Ok(DecodedVideoFrame::Texture(tex))),
                                            Ok(None) => {
                                                decoder_exhausted = true;
                                                None
                                            }
                                            Err(error) => {
                                                tracing::warn!(monitor = %worker_monitor, %error, "texture decode failed; restarting software");
                                                texture_disabled = true;
                                                decoded_restart = true;
                                                None
                                            }
                                        }
                                    } else if info.hwaccel.is_some() && !shared_disabled {
                                        match decoder.next_shared_frame() {
                                            Ok(Some(shared)) => {
                                                tracing::debug!(monitor = %worker_monitor, "shared frame ok");
                                                Some(Ok(DecodedVideoFrame::Shared(shared)))
                                            }
                                            Ok(None) => {
                                                tracing::debug!(monitor = %worker_monitor, "shared frame none");
                                                None
                                            }
                                            Err(error) => {
                                                tracing::warn!(
                                                    monitor = %worker_monitor,
                                                    %error,
                                                    "shared decode failed; falling back to CPU NV12"
                                                );
                                                shared_disabled = true;
                                                continue;
                                            }
                                        }
                                    } else {
                                        tracing::debug!(monitor = %worker_monitor, "using cpu frame path");
                                        match decoder.next_frame_with(luma, chroma) {
                                            Ok(Some(cpu)) => Some(Ok(DecodedVideoFrame::Cpu(cpu))),
                                            Ok(None) => {
                                                decoder_exhausted = true;
                                                None
                                            }
                                            Err(error) => Some(Err(error)),
                                        }
                                    }
                                };
                                if decoded_restart {
                                    break;
                                }
                                match decoded {
                                    None => break,
                                    Some(Err(error)) => {
                                        tracing::warn!(monitor = %worker_monitor, %error, "video decode failed");
                                        return;
                                    }
                                    Some(Ok(frame)) => {
                                        pace(&mut next_due, interval);
                                        if worker_stop.load(Ordering::Relaxed) {
                                            return;
                                        }
                                        if sender.send(frame).is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                            // After a decode loop, if shared path was disabled due to
                            // failure and decoder is not exhausted, restart with software
                            // decode (hwaccel off) to avoid the expensive CPU transfer path.
                            if shared_disabled && info.hwaccel.is_some() && !decoder_exhausted && decode_info.hwaccel != Some("d3d11va") {
                                tracing::info!(monitor = %worker_monitor, "restarting decoder in software mode after shared failure");
                                decode_info.hwaccel = None;
                                shared_disabled = false;
                                continue 'decode;
                            } else if texture_disabled && decode_info.hwaccel == Some("d3d11va") && _worker_device.is_some() && !decoder_exhausted {
                                tracing::info!(monitor = %worker_monitor, "restarting decoder in software mode after texture failure");
                                decode_info.hwaccel = None;
                                texture_disabled = false;
                                shared_disabled = true;
                                continue 'decode;
                            } else if shared_disabled && info.hwaccel.is_some() && decoder_exhausted {
                                tracing::info!(monitor = %worker_monitor, "shared failed and decoder exhausted; not restarting");
                            }
                            break 'decode;
                        }
                    }
                    #[cfg(not(all(windows, feature = "video-ffmpeg")))]
                    {
                        let opened = VideoDecoder::open_with(
                            &path,
                            &info,
                            lwe_platform::piped_child_stdout(FRAME_PIPE_BYTES),
                        );
                        let mut decoder = match opened {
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
                                if pool.len() < RECYCLED_PLANES {
                                    pool.push(buffers);
                                }
                            }
                            let (luma, chroma) = match pool.pop() {
                                Some((luma, chroma)) => (Some(luma), Some(chroma)),
                                None => (None, None),
                            };
                            let decoded = match decoder.next_frame_with(luma, chroma) {
                                Ok(Some(cpu)) => Some(Ok(DecodedVideoFrame::Cpu(cpu))),
                                Ok(None) => None,
                                Err(error) => Some(Err(error)),
                            };
                            match decoded {
                                None => break,
                                Some(Err(error)) => {
                                    tracing::warn!(monitor = %worker_monitor, %error, "video decode failed");
                                    return;
                                }
                                Some(Ok(frame)) => {
                                    pace(&mut next_due, interval);
                                    if worker_stop.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    if sender.send(frame).is_err() {
                                        return;
                                    }
                                }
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
    /// The planes of a skipped CPU frame go back to the decoder, so a backlog
    /// costs no allocations later. Returns the number of frames dropped.
    fn drain_latest(&self) -> (Option<DecodedVideoFrame>, u64) {
        let Some(receiver) = self.frames.as_ref() else {
            return (None, 0);
        };
        let mut latest = None;
        let mut dropped = 0u64;
        while let Ok(frame) = receiver.try_recv() {
            if let Some(previous) = latest.replace(frame) {
                #[allow(irrefutable_let_patterns)]
                if let DecodedVideoFrame::Cpu(prev) = previous {
                    let _ = self.recycle.send((prev.luma, prev.chroma));
                }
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
///
/// `boot` is the process start, used to report the start-to-first-frame time
/// (NFR-5).
pub fn run(
    config: Config,
    config_path: PathBuf,
    commands: Arc<Mutex<Receiver<Command>>>,
    loads: Sender<LoadJob>,
    snapshot: Arc<Mutex<Snapshot>>,
    boot: Instant,
    waker: Waker,
) -> Result<(), String> {
    let config_dir = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // Falls back to the config directory when the cache directory cannot be
    // resolved, so a still image still gets a usable file.
    let cache_dir = lwe_core::paths::cache_dir().unwrap_or_else(|_| config_dir.clone());
    let wallpaper_file = cache_dir.join(WALLPAPER_FILE);

    let backend = lwe_platform::detect().map_err(|error| error.to_string())?;
    tracing::info!(backend = backend.name(), "render backend ready");
    let adapter = backend.adapter_name();

    let mut state = State {
        backend,
        renderer: Renderer::new(&[]).map_err(|error| error.to_string())?,
        config,
        config_dir,
        cache_dir,
        wallpaper_file,
        commands,
        loads,
        snapshot,
        attached: BTreeMap::new(),
        frame_drops: 0,
        cache: HashMap::new(),
        pending_still: HashSet::new(),
        videos: HashMap::new(),
        playlists: HashMap::new(),
        shader_files: HashMap::new(),
        paused: false,
        manual_pause: false,
        pause_reason: None,
        adapter,
        last_policy: Instant::now() - Duration::from_secs(1),
        last_hot_reload: Instant::now(),
        last_publish: Instant::now(),
        next_frame: Instant::now(),
        last_poll: Instant::now(),
        last_attach_check: Instant::now(),
        attach_retry_at: Instant::now(),
        attach_backoff: ATTACH_BACKOFF_MIN,
        monitor_count: 0,
        boot,
        startup_ms: None,
        pending_loads: 0,
        waker,
        frame_tap_key: None,
        frame_tap_size: (0, 0),
        video_tap: None,
        frame_tap_retry_at: Instant::now(),
    };

    state
        .renderer
        .set_crossfade(Duration::from_millis(u64::from(
            state.config.general.crossfade_ms,
        )));

    state.attach_pending();
    state.publish();
    state.reload_assignments();

    loop {
        let received = match state.commands.lock() {
            Ok(receiver) => receiver.try_recv(),
            Err(_) => break,
        };
        match received {
            Ok(Command::Shutdown) => break,
            Ok(command) => state.handle(command),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
        }

        // Throttle platform polling and attach checks; 50 ms is well within
        // the shell-restart detection budget (target ~0.5 s).
        if state.last_poll.elapsed() >= Duration::from_millis(50) {
            state.poll_platform();
            state.last_poll = Instant::now();
        }
        if state.last_attach_check.elapsed() >= Duration::from_millis(250) {
            state.retry_attach();
            state.last_attach_check = Instant::now();
        }
        // A paused daemon must not upload frames either: nothing presents them,
        // so the GPU queue would keep the staging copies of every upload alive
        // and memory would grow without bound. Skipping `tick_videos` also
        // blocks the decode worker on the full channel, which stops decoding.
        if !state.paused {
            state.tick_videos();
            state.tick_playlists();
            state.prepare_frame_tap();
            state.renderer.render_all();
            state.finish_frame_tap();
            state.finish_still_transitions();
            if state.renderer.presented_frames() > 0 {
                // The first frame the GPU put on a surface is the video and
                // shader equivalent of handing an image to the desktop (NFR-5).
                state.note_first_frame();
            }
        }
        state.hot_reload();
        if state.last_policy.elapsed() >= Duration::from_millis(500) {
            state.refresh_policy();
        }

        if state.last_publish.elapsed() >= Duration::from_millis(500) {
            state.publish();
        }

        state.next_frame += ANIMATION_FRAME_BUDGET;
        let now = Instant::now();
        // Wake at the earlier of the next shader frame, the next video frame,
        // or a 100 ms event-poll deadline. Only a shader needs a fixed rate;
        // video and still images would otherwise wake the loop 60 times a
        // second for nothing, which costs measurable CPU (NFR-2).
        let event_cap = now + Duration::from_millis(100);
        let mut wake = if state.renderer.has_animation() {
            state.next_frame.min(event_cap)
        } else {
            event_cap
        };
        // While paused no video frame is due: a stale `next_due` would make the
        // loop spin forever, so only the animation budget and the event
        // deadline apply.
        if !state.paused {
            for playback in state.videos.values() {
                if playback.next_due < wake {
                    wake = playback.next_due;
                }
            }
        }
        if wake > now {
            // Wait for the deadline, or for a finished load to interrupt it.
            state.waker.wait(wake - now);
        } else {
            state.next_frame = now;
        }
    }

    state.backend.clear_frame_tap();
    state.video_tap = None;
    state.renderer.detach_all();
    state.backend.release_video_presenter(None);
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

/// Name of the still image handed to the OS desktop wallpaper.
const WALLPAPER_FILE: &str = "wallpaper.png";

/// Frame budget for shader wallpapers. There is no fps cap in the config, so
/// animated shaders run at a fixed 60 Hz and video paces itself by its own
/// presentation timestamps.
const ANIMATION_FRAME_BUDGET: Duration = Duration::from_millis(16);

struct State {
    backend: Box<dyn DisplayBackend>,
    renderer: Renderer,
    config: Config,
    config_dir: PathBuf,
    cache_dir: PathBuf,
    /// Where still images are prepared for the OS desktop wallpaper.
    wallpaper_file: PathBuf,
    commands: Arc<Mutex<Receiver<Command>>>,
    loads: Sender<LoadJob>,
    snapshot: Arc<Mutex<Snapshot>>,
    attached: BTreeMap<MonitorId, SurfaceHandle>,
    /// Decoded frames discarded by the drop-oldest policy.
    frame_drops: u64,
    cache: HashMap<MonitorId, Cached>,
    /// Monitors whose still-image crossfade is still on the GPU and must be
    /// handed to the OS desktop wallpaper when the fade finishes.
    pending_still: HashSet<MonitorId>,
    /// Loads sent to the loader but not applied or failed yet. Keeps the
    /// desktop wallpaper from being repainted just before our own paint.
    pending_loads: usize,
    videos: HashMap<MonitorId, VideoPlayback>,
    playlists: HashMap<MonitorId, PlaylistProgress>,
    shader_files: HashMap<MonitorId, (PathBuf, SystemTime)>,
    /// Effective pause state (manual or power rule).
    paused: bool,
    /// Whether the user asked to pause (`lwe pause`).
    manual_pause: bool,
    /// Why rendering is paused right now, for logs.
    pause_reason: Option<PauseReason>,
    adapter: Option<String>,
    last_policy: Instant,
    last_hot_reload: Instant,
    last_publish: Instant,
    next_frame: Instant,
    /// Last time the platform was polled for events.
    last_poll: Instant,
    /// Last time attach completion was checked.
    last_attach_check: Instant,
    /// When the next attach attempt may run after a failure.
    attach_retry_at: Instant,
    /// Number of monitors seen by the last enumeration. Used to skip the
    /// periodic monitor walk when every monitor already has a surface.
    monitor_count: usize,
    attach_backoff: Duration,
    /// Process start, for the first-frame measurement (NFR-5).
    boot: Instant,
    /// Start to first wallpaper on screen, recorded once (NFR-5).
    startup_ms: Option<f32>,
    /// Signalled when a load finishes, so the loop stops sleeping.
    waker: Waker,
    /// Target key currently bound to the cross-process frame tap.
    frame_tap_key: Option<u64>,
    /// Size of the active frame tap, for resize detection.
    frame_tap_size: (u32, u32),
    /// Monitor whose native video presenter owns the frame tap.
    video_tap: Option<MonitorId>,
    /// Next time a failed native frame tap creation may be retried.
    frame_tap_retry_at: Instant,
}

struct Cached {
    spec: WallpaperSpec,
    fit: Fit,
    loaded: Arc<Loaded>,
    /// True once this still image was handed to the OS desktop wallpaper.
    painted: bool,
}

/// Where a monitor is in its playlist (FR-1.5).
struct PlaylistProgress {
    /// Snapshot used to detect config edits that must restart the cycle.
    entries: Vec<WallpaperSpec>,
    interval: Duration,
    order: PlaylistOrder,
    current: usize,
    next_at: Instant,
    rng: u64,
}

fn effective_entry<'a>(
    config: &'a Config,
    monitor: &MonitorId,
) -> Option<&'a lwe_core::config::MonitorConfig> {
    config
        .monitors
        .get(monitor.as_str())
        .or(config.default.as_ref())
}

fn seed_rng() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1
}

fn xorshift(mut value: u64) -> u64 {
    if value == 0 {
        value = 0x9E37_79B9_7F4A_7C15;
    }
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    value
}

impl State {
    /// Record the moment the first wallpaper reached the screen (NFR-5).
    ///
    /// Two paths can make content visible: the OS desktop wallpaper call and
    /// the first presented GPU frame. Whichever happens first wins; later
    /// applies (a monitor added, a wallpaper changed) must not overwrite it.
    fn note_first_frame(&mut self) {
        if self.startup_ms.is_some() {
            return;
        }
        let ms = self.boot.elapsed().as_secs_f32() * 1_000.0;
        self.startup_ms = Some(ms);
        tracing::info!(startup_ms = ms, "first wallpaper visible");
    }

    /// Release the native D3D11 presenter for a monitor before its video or
    /// surface goes away, so the DXGI swapchain dies before the HWND (INV-11).
    fn release_video_presenter_for(&mut self, monitor: &MonitorId) {
        if let Some(handle) = self.attached.get(monitor).copied() {
            self.backend.release_video_presenter(Some(handle));
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Config(config) => {
                self.config = *config;
                self.renderer.set_crossfade(Duration::from_millis(u64::from(
                    self.config.general.crossfade_ms,
                )));
                self.reload_assignments();
                self.refresh_policy();
            }
            Command::Apply {
                targets,
                spec,
                fit,
                loaded,
            } => {
                let loaded = Arc::new(loaded);
                let applied = targets.len();
                let crossfade_ms = self.config.general.crossfade_ms;
                let native_video = self.backend.capabilities().native_video_presenter;
                let new_is_video = matches!(loaded.as_ref(), Loaded::Video { .. });
                for monitor in targets {
                    self.pending_still.remove(&monitor);
                    let handle = self.attached.get(&monitor).copied();
                    // Any new content replaces a running video.
                    let was_video = self.videos.remove(&monitor).is_some();
                    if was_video && new_is_video && native_video {
                        // Keep the native swapchain so the presenter can fade
                        // its last frame into the next video (FR-1.6).
                        if crossfade_ms > 0
                            && let Some(handle) = handle
                        {
                            self.backend.begin_video_crossfade(handle, crossfade_ms);
                        }
                    } else {
                        self.release_video_presenter_for(&monitor);
                    }
                    if let Some(handle) = handle {
                        if new_is_video && native_video {
                            // The native presenter owns the window now; stop
                            // any GPU content from drawing over it.
                            self.renderer.clear(handle.0);
                        } else {
                            // A still image shown by the OS has no GPU content
                            // to fade from. Upload the previous image first so
                            // image→image and image→shader/video can fade
                            // (FR-1.6).
                            if crossfade_ms > 0 && !self.renderer.has_content(handle.0) {
                                let previous = self.cache.get(&monitor).and_then(|cached| {
                                    match cached.loaded.as_ref() {
                                        Loaded::Image {
                                            width,
                                            height,
                                            rgba,
                                        } if !rgba.is_empty() => {
                                            Some(((*width, *height), rgba.clone(), cached.fit))
                                        }
                                        _ => None,
                                    }
                                });
                                if let Some((size, rgba, fit)) = previous
                                    && self.ensure_gpu_target(&monitor, handle)
                                {
                                    let _ = self.renderer.set_image(handle.0, size, &rgba, fit);
                                }
                            }
                            // GPU content fades in from whatever is on screen
                            // when the renderer supports it (FR-1.6).
                            self.renderer.begin_transition(handle.0);
                        }
                    }
                    if let Loaded::Video { path, info } = loaded.as_ref() {
                        // Zero-copy decode needs our device, so bring the GPU up
                        // before the worker opens the decoder. A native D3D11
                        // presenter (ADR-0009) needs no wgpu device, so skip the
                        // GPU target there and let tick_videos present natively.
                        let native = self.backend.capabilities().native_video_presenter;
                        if !native {
                            if let Some(handle) = self.attached.get(&monitor).copied() {
                                self.ensure_gpu_target(&monitor, handle);
                            }
                        }
                        self.videos.insert(
                            monitor.clone(),
                            VideoPlayback::spawn(
                                &monitor,
                                path.clone(),
                                {
                                    let mut spawn_info = info.clone();
                                    if native && spawn_info.hwaccel.is_some() {
                                        spawn_info.hwaccel = Some("d3d11va");
                                    }
                                    spawn_info
                                },
                                if native {
                                    self.backend.native_video_device()
                                } else {
                                    self.renderer.raw_d3d12_device()
                                },
                            ),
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
                            painted: false,
                        },
                    );
                    self.upload(&monitor);
                    tracing::info!(monitor = %monitor, wallpaper = %spec, "wallpaper applied");
                }
                self.pending_loads = self.pending_loads.saturating_sub(applied);
            }
            Command::LoadFailed {
                targets,
                spec,
                error,
            } => {
                for monitor in targets.iter() {
                    tracing::warn!(monitor = %monitor, wallpaper = %spec, %error, "wallpaper failed to load");
                }
                self.pending_loads = self.pending_loads.saturating_sub(targets.len());
                // Nothing will paint, so a wallpaper left over by a killed run
                // can go back now instead of at shutdown.
                self.release_desktop_wallpaper();
            }
            Command::SetPaused(paused) => {
                self.manual_pause = paused;
                self.refresh_policy();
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
        self.playlists
            .retain(|monitor, _| connected.contains(monitor));

        for monitor in monitors {
            let playlist_entry = effective_entry(&self.config, &monitor.id)
                .filter(|entry| !entry.playlist.is_empty())
                .map(|entry| {
                    (
                        entry.playlist.clone(),
                        Duration::from_secs(entry.playlist_interval_secs.max(1)),
                        entry.playlist_order,
                        entry.fit.unwrap_or_default(),
                    )
                });
            let assignment = if let Some((playlist, interval, order, fit)) = playlist_entry {
                let now = Instant::now();
                let progress =
                    self.playlists
                        .entry(monitor.id.clone())
                        .or_insert_with(|| PlaylistProgress {
                            entries: playlist.clone(),
                            interval,
                            order,
                            current: 0,
                            next_at: now + interval,
                            rng: seed_rng(),
                        });
                if progress.entries != playlist
                    || progress.interval != interval
                    || progress.order != order
                {
                    progress.entries = playlist.clone();
                    progress.interval = interval;
                    progress.order = order;
                    progress.current = 0;
                    progress.next_at = now + interval;
                }
                let index = progress.current % playlist.len();
                Some(assignment::Assignment {
                    spec: playlist[index].clone(),
                    fit,
                })
            } else {
                self.playlists.remove(&monitor.id);
                assignment::resolve(&self.config, &monitor.id)
            };

            let Some(assignment) = assignment else {
                // Explicit opt-out or nothing configured: stop showing content.
                if self.cache.remove(&monitor.id).is_some() {
                    if let Some(handle) = self.attached.get(&monitor.id) {
                        self.renderer.clear(handle.0);
                    }
                    self.shader_files.remove(&monitor.id);
                }
                self.pending_still.remove(&monitor.id);
                self.videos.remove(&monitor.id);
                self.release_video_presenter_for(&monitor.id);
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
                cache_dir: self.cache_dir.clone(),
                max_height: media_cap(&self.config, &monitor),
                hw_decode: self.config.media.hw_decode,
            };
            if self.loads.send(job).is_err() {
                tracing::warn!("loader thread stopped; cannot apply wallpapers");
                return;
            }
            self.pending_loads += 1;
        }
        self.release_gpu_if_unused();
        self.release_desktop_wallpaper();
    }

    /// Advance every playlist whose interval has elapsed (FR-1.5).
    fn tick_playlists(&mut self) {
        let now = Instant::now();
        let due: Vec<MonitorId> = self
            .playlists
            .iter()
            .filter(|(_, progress)| now >= progress.next_at)
            .map(|(monitor, _)| monitor.clone())
            .collect();
        if due.is_empty() {
            return;
        }
        let monitors = self.backend.monitors().unwrap_or_default();
        for monitor in due {
            let Some(entry) = effective_entry(&self.config, &monitor) else {
                continue;
            };
            let playlist = entry.playlist.clone();
            if playlist.is_empty() {
                continue;
            }
            let fit = entry.fit.unwrap_or_default();
            let next_index = match self.playlists.get_mut(&monitor) {
                Some(progress) => {
                    let len = playlist.len();
                    let next = match progress.order {
                        PlaylistOrder::Sequential => (progress.current + 1) % len,
                        PlaylistOrder::Shuffle => {
                            if len <= 1 {
                                0
                            } else {
                                progress.rng = xorshift(progress.rng);
                                let offset = (progress.rng as usize % (len - 1)) + 1;
                                (progress.current + offset) % len
                            }
                        }
                    };
                    progress.current = next;
                    progress.next_at = now + progress.interval;
                    next
                }
                None => continue,
            };
            let spec = playlist[next_index % playlist.len()].clone();
            let max_height = monitors
                .iter()
                .find(|info| info.id == monitor)
                .map(|info| media_cap(&self.config, info))
                .unwrap_or(self.config.media.max_height);
            tracing::info!(monitor = %monitor, wallpaper = %spec, "playlist advancing");
            let job = LoadJob {
                targets: vec![monitor.clone()],
                spec,
                fit,
                library: self.config.general.library.clone(),
                config_dir: self.config_dir.clone(),
                cache_dir: self.cache_dir.clone(),
                max_height,
                hw_decode: self.config.media.hw_decode,
            };
            if self.loads.send(job).is_err() {
                tracing::warn!("loader thread stopped; cannot advance playlists");
                return;
            }
            self.pending_loads += 1;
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
                    self.release_video_presenter_for(&monitor);
                    if let Some(handle) = self.attached.remove(&monitor) {
                        self.renderer.detach(handle.0);
                        let _ = self.backend.destroy_surface(handle);
                    }
                    self.cache.remove(&monitor);
                    self.pending_still.remove(&monitor);
                    self.videos.remove(&monitor);
                    self.playlists.remove(&monitor);
                    self.shader_files.remove(&monitor);
                    self.release_gpu_if_unused();
                }
                DisplayEvent::MonitorChanged(monitor) => {
                    self.backend.clear_frame_tap();
                    self.frame_tap_key = None;
                    self.video_tap = None;
                    self.frame_tap_size = (0, 0);
                    if let Some(handle) = self.attached.get(&monitor.id).copied() {
                        let _ = self.backend.resize_surface(handle, monitor.size_px);
                        if self.renderer.has_target(handle.0) {
                            if let Err(error) = self.renderer.resize(handle.0, monitor.size_px) {
                                tracing::warn!(monitor = %monitor.id, %error, "failed to resize");
                            }
                        } else {
                            // Still image: repaint at the new size.
                            self.upload(&monitor.id);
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
        self.backend.clear_frame_tap();
        self.frame_tap_key = None;
        self.video_tap = None;
        self.frame_tap_size = (0, 0);
        self.backend.release_video_presenter(None);
        self.renderer.detach_all();
        for (_, handle) in std::mem::take(&mut self.attached) {
            let _ = self.backend.destroy_surface(handle);
        }
        self.attach_pending();
    }

    /// Make sure the GPU renderer owns a surface for `monitor`.
    ///
    /// Surfaces are created only when content needs the GPU: still images are
    /// painted by the platform backend and keep the process free of a GPU
    /// device. Returns `false` when the surface cannot be created.
    fn ensure_gpu_target(&mut self, monitor: &MonitorId, handle: SurfaceHandle) -> bool {
        if self.renderer.has_target(handle.0) {
            return true;
        }
        let Some(window) = self.backend.native_window(handle) else {
            return false;
        };
        match self.renderer.attach(handle.0, window) {
            Ok(()) => {
                tracing::info!(monitor = %monitor, "GPU surface attached");
                true
            }
            Err(error) => {
                tracing::warn!(monitor = %monitor, %error, "failed to create a GPU surface");
                false
            }
        }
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
        // The common case is "everything is attached": do not walk the
        // monitor list four times a second for nothing.
        if self.attached.len() >= self.monitor_count {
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

    /// Create any missing wallpaper windows and re-upload cached content.
    ///
    /// No GPU surface is created here; see [`Self::ensure_gpu_target`].
    /// Returns `true` when every monitor has a window.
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
            if self.attached.contains_key(&monitor.id) {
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
            self.attached.insert(monitor.id.clone(), handle);
            tracing::info!(monitor = %monitor.id, "wallpaper window attached");
            // Content may already be cached (e.g. after a shell restart).
            self.upload(&monitor.id);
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
        let loaded = Arc::clone(&cached.loaded);
        let fit = cached.fit;
        match loaded.as_ref() {
            Loaded::Image {
                width,
                height,
                rgba,
            } => self.apply_image(monitor, handle, (*width, *height), rgba, fit),
            Loaded::Shader { source, .. } => {
                if self.ensure_gpu_target(monitor, handle) {
                    if let Err(error) = self.renderer.set_shader(handle.0, source) {
                        tracing::warn!(monitor = %monitor, %error, "failed to apply wallpaper");
                    }
                }
            }
            // Frames arrive through `tick_videos`; nothing to upload yet.
            Loaded::Video { .. } => {}
        }
        self.release_gpu_if_unused();
        self.release_desktop_wallpaper();
    }

    /// Release the GPU device when no monitor has active GPU content or an
    /// active video stream waiting for its first frame.
    fn release_gpu_if_unused(&mut self) {
        if self.videos.is_empty() && self.renderer.release_gpu_if_idle() {
            self.frame_tap_key = None;
            self.video_tap = None;
            self.backend.clear_frame_tap();
        }
    }

    /// Bind the frame tap to the first target with GPU content, or refresh its
    /// sequence before a render pass.
    fn prepare_frame_tap(&mut self) {
        if !self.config.general.frame_tap {
            if self.frame_tap_key.take().is_some()
                || self.video_tap.take().is_some()
                || self.frame_tap_size != (0, 0)
            {
                self.renderer.clear_frame_tap();
                self.backend.clear_frame_tap();
                self.frame_tap_size = (0, 0);
            }
            return;
        }
        let key = self
            .frame_tap_key
            .filter(|key| self.renderer.has_content(*key))
            .or_else(|| {
                self.attached
                    .values()
                    .map(|handle| handle.0)
                    .find(|key| self.renderer.has_content(*key))
            });
        let Some(key) = key else {
            // Native video presents outside wgpu and publishes its own frames.
            // It still needs a tap created at the monitor size so the presenter
            // can copy each presented frame into the shared ring.
            if self.videos.is_empty() {
                if self.video_tap.take().is_some() || self.frame_tap_size != (0, 0) {
                    self.frame_tap_size = (0, 0);
                    self.backend.clear_frame_tap();
                }
                return;
            }
            if self
                .video_tap
                .as_ref()
                .is_some_and(|monitor| self.videos.contains_key(monitor))
            {
                return;
            }
            if Instant::now() < self.frame_tap_retry_at {
                return;
            }
            let target = self
                .videos
                .keys()
                .find(|monitor| self.attached.contains_key(*monitor))
                .and_then(|monitor| {
                    let id = monitor.clone();
                    self.backend
                        .monitors()
                        .ok()?
                        .into_iter()
                        .find(|info| info.id == id)
                        .map(|info| (id, info.size_px))
                });
            let Some((monitor, size)) = target else {
                return;
            };
            match self.backend.create_frame_tap(size.0, size.1) {
                Ok(Some(info)) => {
                    tracing::info!(
                        monitor = %monitor,
                        width = size.0,
                        height = size.1,
                        slots = ?info.slot_names,
                        "native video frame tap bound"
                    );
                    self.frame_tap_key = None;
                    self.frame_tap_size = size;
                    self.video_tap = Some(monitor);
                }
                Ok(None) => {
                    self.frame_tap_retry_at = Instant::now() + Duration::from_secs(1);
                    tracing::warn!(
                        width = size.0,
                        height = size.1,
                        "native video frame tap unavailable"
                    );
                }
                Err(error) => {
                    self.frame_tap_retry_at = Instant::now() + Duration::from_secs(1);
                    tracing::warn!(%error, "could not create the shared frame tap");
                }
            }
            return;
        };
        self.video_tap = None;
        let Some(size) = self.renderer.target_size(key) else {
            return;
        };
        if self.frame_tap_key != Some(key) || self.frame_tap_size != size {
            if self.frame_tap_size != size {
                self.backend.clear_frame_tap();
            }
            match self.backend.create_frame_tap(size.0, size.1) {
                Ok(Some(info)) => {
                    let names = [info.slot_names[0].as_str(), info.slot_names[1].as_str()];
                    match self.renderer.set_frame_tap(key, size.0, size.1, names) {
                        Ok(()) => {
                            self.frame_tap_key = Some(key);
                            self.frame_tap_size = size;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "could not import the shared frame tap");
                            self.renderer.clear_frame_tap();
                            self.backend.clear_frame_tap();
                            self.frame_tap_key = None;
                            return;
                        }
                    }
                }
                Ok(None) => {
                    self.frame_tap_key = None;
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, "could not create the shared frame tap");
                    self.backend.clear_frame_tap();
                    self.frame_tap_key = None;
                    return;
                }
            }
        }
        let next = self.backend.frame_tap_sequence() + 1;
        self.renderer.set_frame_tap_sequence(next);
    }

    /// Publish the frame sequence the renderer actually copied this pass.
    fn finish_frame_tap(&mut self) {
        if let Some(sequence) = self.renderer.take_frame_tap_copied() {
            self.backend.publish_frame_tap(sequence);
        }
    }

    /// Put the user's wallpaper back when no monitor shows a still image.
    ///
    /// The desktop wallpaper is global, so it stays only while at least one
    /// monitor displays a still image (INV-11). A load still in flight also
    /// keeps it: that paint is a few milliseconds away, and repainting the
    /// user's wallpaper first would cost a full desktop refresh only to be
    /// overwritten right after (NFR-5).
    fn release_desktop_wallpaper(&mut self) {
        if self.pending_loads > 0 {
            return;
        }
        let still_in_use = self
            .cache
            .values()
            .any(|cached| matches!(cached.loaded.as_ref(), Loaded::Image { .. }));
        if !still_in_use {
            self.backend.restore_desktop_wallpaper();
        }
    }

    /// Show a still image without a GPU device.
    ///
    /// The image is handed to the OS desktop when the backend has a wallpaper
    /// API; only backends without one fall back to the GPU renderer. A still
    /// image never animates, so paying for a device and a swapchain would only
    /// cost memory (NFR-4).
    fn apply_image(
        &mut self,
        monitor: &MonitorId,
        handle: SurfaceHandle,
        size: (u32, u32),
        rgba: &[u8],
        fit: Fit,
    ) {
        if rgba.is_empty() && self.backend.has_painted_this_session() {
            self.renderer.detach(handle.0);
            self.release_gpu_if_unused();
            return;
        }
        // While a crossfade is running the still image stays on the GPU so the
        // blend can draw it (FR-1.6). Once the fade ends it goes back to the OS.
        if self.renderer.transition_active(handle.0) && self.ensure_gpu_target(monitor, handle) {
            if let Err(error) = self.renderer.set_image(handle.0, size, rgba, fit) {
                tracing::warn!(monitor = %monitor, %error, "failed to apply wallpaper");
            } else if self.backend.capabilities().desktop_wallpaper {
                self.pending_still.insert(monitor.clone());
            }
            self.release_gpu_if_unused();
            return;
        }
        // Same still image already handed to the OS (shell restart, reload).
        if self.cache.get(monitor).is_some_and(|cached| cached.painted) {
            self.renderer.detach(handle.0);
            self.release_gpu_if_unused();
            return;
        }
        if self.show_as_desktop_wallpaper(size, rgba) {
            // The OS desktop owns the still image; drop any GPU target.
            self.renderer.detach(handle.0);
            if let Some(cached) = self.cache.get_mut(monitor) {
                cached.painted = true;
            }
            self.note_first_frame();
            self.release_gpu_if_unused();
            return;
        }
        if self.ensure_gpu_target(monitor, handle) {
            if let Err(error) = self.renderer.set_image(handle.0, size, rgba, fit) {
                tracing::warn!(monitor = %monitor, %error, "failed to apply wallpaper");
            }
        }
        self.release_gpu_if_unused();
    }

    /// Hand still images to the OS once their crossfade finished (FR-1.6).
    fn finish_still_transitions(&mut self) {
        if self.pending_still.is_empty() {
            return;
        }
        let monitors: Vec<MonitorId> = self.pending_still.iter().cloned().collect();
        for monitor in monitors {
            let Some(handle) = self.attached.get(&monitor).copied() else {
                self.pending_still.remove(&monitor);
                continue;
            };
            if self.renderer.is_fading(handle.0) {
                continue;
            }
            self.pending_still.remove(&monitor);
            let Some(cached) = self.cache.get(&monitor) else {
                continue;
            };
            let loaded = Arc::clone(&cached.loaded);
            let Loaded::Image {
                width,
                height,
                rgba,
            } = loaded.as_ref()
            else {
                continue;
            };
            if rgba.is_empty() || !self.show_as_desktop_wallpaper((*width, *height), rgba) {
                // Keep the GPU image if the OS wallpaper call fails.
                continue;
            }
            self.renderer.detach(handle.0);
            if let Some(cached) = self.cache.get_mut(&monitor) {
                cached.painted = true;
            }
            self.note_first_frame();
            self.release_gpu_if_unused();
        }
    }

    /// Write the still image to the cache and let the OS paint the desktop.
    ///
    /// Returns `false` when the backend has no wallpaper API or the file cannot
    /// be written; the caller then uses the GPU path.
    fn show_as_desktop_wallpaper(&mut self, size: (u32, u32), rgba: &[u8]) -> bool {
        if let Some(parent) = self.wallpaper_file.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                tracing::warn!(path = %parent.display(), %error, "cannot create the cache directory");
                return false;
            }
        }
        let encode_started = Instant::now();
        if let Err(error) = lwe_media::image::save_png(&self.wallpaper_file, size.0, size.1, rgba) {
            tracing::warn!(path = %self.wallpaper_file.display(), %error, "cannot write the wallpaper image");
            return false;
        }
        let encoded_at = Instant::now();
        tracing::debug!(
            encode_ms = (encoded_at - encode_started).as_secs_f64() * 1_000.0,
            "wallpaper image encoded"
        );
        let painted = match self.backend.set_desktop_wallpaper(&self.wallpaper_file) {
            Ok(true) => {
                tracing::debug!(
                    set_ms = encoded_at.elapsed().as_secs_f64() * 1_000.0,
                    "desktop wallpaper set"
                );
                true
            }
            Ok(false) => false,
            Err(error) => {
                tracing::warn!(%error, "cannot set the desktop wallpaper");
                false
            }
        };
        if painted {
            self.backend.mark_painted();
        }
        painted
    }

    /// Upload due video frames, one per monitor per source interval.
    fn tick_videos(&mut self) {
        if self.videos.is_empty() {
            return;
        }
        let monitors: Vec<MonitorId> = self.videos.keys().cloned().collect();
        let mut ready: Vec<(MonitorId, DecodedVideoFrame)> = Vec::new();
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
                None => {
                    playback.next_due = now
                        + (playback.interval / 4)
                            .clamp(Duration::from_millis(4), Duration::from_millis(16));
                }
            }
        }
        for (monitor, frame) in ready {
            let fit = self
                .cache
                .get(&monitor)
                .map(|cached| cached.fit)
                .unwrap_or(Fit::Cover);
            if let Some(handle) = self.attached.get(&monitor).copied() {
                match frame {
                    // The CPU path is used on every backend, and on Windows it is
                    // also the software fallback when shared-texture decode fails
                    // mid-file, so it must never be compiled out.
                    DecodedVideoFrame::Cpu(cpu) => {
                        let VideoFrame {
                            width,
                            height,
                            luma,
                            chroma,
                        } = cpu;
                        // Native D3D11 presenter first (ADR-0009): no wgpu
                        // device is created for this frame. Strides are tight
                        // (`width * height` luma, `width * height / 2` chroma).
                        let presented = self
                            .backend
                            .present_video_nv12(
                                handle,
                                VideoNv12Frame {
                                    width,
                                    height,
                                    y: &luma,
                                    y_stride: width,
                                    uv: &chroma,
                                    uv_stride: width,
                                    fit,
                                },
                            )
                            .ok()
                            .unwrap_or(false);
                        if presented {
                            // Native presents never touch wgpu, so the main loop's
                            // `presented_frames` check cannot see this one (NFR-5).
                            self.note_first_frame();
                            if let Some(playback) = self.videos.get(&monitor) {
                                let _ = playback.recycle.send((luma, chroma));
                            }
                            continue;
                        }
                        if !self.renderer.has_target(handle.0)
                            && !self.ensure_gpu_target(&monitor, handle)
                        {
                            continue;
                        }
                        let planes = Nv12Planes {
                            size: (width, height),
                            luma: &luma,
                            chroma: &chroma,
                        };
                        if let Err(error) = self.renderer.update_video(handle.0, planes, fit) {
                            tracing::warn!(monitor = %monitor, %error, "failed to upload a video frame");
                        }
                        if let Some(playback) = self.videos.get(&monitor) {
                            let _ = playback.recycle.send((luma, chroma));
                        }
                    }
                    #[cfg(all(windows, feature = "video-ffmpeg"))]
                    DecodedVideoFrame::Texture(tex) => {
                        let presented = self.backend.present_video_texture(
                            handle,
                            VideoTextureFrame {
                                texture_ptr: tex.texture_ptr,
                                array_slice: tex.array_slice,
                                width: tex.width,
                                height: tex.height,
                                fit,
                            },
                        );
                        match presented {
                            Ok(true) => self.note_first_frame(),
                            Ok(false) => {
                                tracing::debug!(monitor = %monitor, "present_video_texture unsupported")
                            }
                            Err(error) => {
                                tracing::debug!(monitor = %monitor, %error, "present_video_texture failed")
                            }
                        }
                    }
                    #[cfg(all(windows, feature = "video-ffmpeg"))]
                    DecodedVideoFrame::Shared(shared) => {
                        if let Err(error) = self.renderer.set_video_shared(
                            handle.0,
                            shared.width,
                            shared.height,
                            shared.handle,
                            shared.resource_ptr,
                            fit,
                        ) {
                            tracing::warn!(monitor = %monitor, %error, "failed to import a shared video frame");
                        }
                    }
                }
            }
        }
    }

    /// Re-evaluate the pause policy from the observed environment (FR-6.2–6.4).
    fn refresh_policy(&mut self) {
        self.last_policy = Instant::now();
        let mut env = self.backend.environment();
        env.manual_pause = self.manual_pause;
        let policy = PowerPolicy {
            pause_on_fullscreen: self.config.general.pause_on_fullscreen,
            pause_on_battery_below: self.config.general.pause_on_battery_below,
        };
        let reason = match policy::decide(&env, &policy) {
            PlaybackState::Playing => None,
            PlaybackState::Paused { reason } => Some(reason),
        };
        self.apply_pause_state(reason);
    }

    /// Apply a new effective pause state, tearing down or restoring content.
    fn apply_pause_state(&mut self, reason: Option<PauseReason>) {
        let paused = reason.is_some();
        if self.paused == paused && self.pause_reason == reason {
            return;
        }
        self.paused = paused;
        self.pause_reason = reason;
        tracing::info!(paused, ?reason, "rendering state changed");
        if paused {
            self.pending_still.clear();
            self.backend.clear_frame_tap();
            self.frame_tap_key = None;
            self.video_tap = None;
            self.frame_tap_size = (0, 0);
            for monitor in self.attached.keys().cloned().collect::<Vec<_>>() {
                self.release_video_presenter_for(&monitor);
            }
            self.videos.clear();
            self.renderer.detach_all();
            self.release_gpu_if_unused();
        } else {
            let monitors: Vec<MonitorId> = self.cache.keys().cloned().collect();
            for monitor in monitors {
                let Some(cached) = self.cache.get(&monitor) else {
                    continue;
                };
                let loaded = Arc::clone(&cached.loaded);
                match loaded.as_ref() {
                    Loaded::Shader { .. } => self.upload(&monitor),
                    Loaded::Video { path, info } => {
                        let native = self.backend.capabilities().native_video_presenter;
                        if !native {
                            if let Some(handle) = self.attached.get(&monitor).copied() {
                                self.ensure_gpu_target(&monitor, handle);
                            }
                        }
                        self.videos.insert(
                            monitor.clone(),
                            VideoPlayback::spawn(
                                &monitor,
                                path.clone(),
                                {
                                    let mut spawn_info = info.clone();
                                    if native && spawn_info.hwaccel.is_some() {
                                        spawn_info.hwaccel = Some("d3d11va");
                                    }
                                    spawn_info
                                },
                                if native {
                                    self.backend.native_video_device()
                                } else {
                                    self.renderer.raw_d3d12_device()
                                },
                            ),
                        );
                    }
                    Loaded::Image { .. } => {}
                }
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
                cache_dir: self.cache_dir.clone(),
                // Hot reload only re-reads shader files; the cap is irrelevant.
                max_height: self.config.media.max_height,
                hw_decode: self.config.media.hw_decode,
            };
            if self.loads.send(job).is_err() {
                return;
            }
        }
    }

    fn publish(&mut self) {
        let monitors = self.backend.monitors().unwrap_or_default();
        self.monitor_count = monitors.len();
        let assignments = monitors
            .iter()
            .filter(|monitor| assignment::resolve(&self.config, &monitor.id).is_some())
            .count();
        // A native video presenter never creates a wgpu target, so `attached`
        // must count monitors with a running video as rendering too (ADR-0009).
        // Tools such as `lwe-bench --scenario video` refuse to run at 0.
        let attached = self
            .attached
            .iter()
            .filter(|(monitor, handle)| {
                self.renderer.has_content(handle.0) || self.videos.contains_key(*monitor)
            })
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
            gpu_frame_ms: self.renderer.gpu_frame_ms(),
            gpu_frame_max_ms: self.renderer.gpu_frame_worst_ms(),
            startup_ms: self.startup_ms,
            renderer_error: None,
            adapter: self.adapter.clone(),
        };
    }
}
