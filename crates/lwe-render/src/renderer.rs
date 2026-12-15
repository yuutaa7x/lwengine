//! Owns one wgpu surface per monitor and draws the assigned content.
//!
//! The renderer borrows native windows through [`lwe_core::native::NativeWindow`],
//! never OS types. Surfaces are created from the backend-owned window handle and
//! dropped before the backend destroys the window.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use lwe_core::config::Fit;
use lwe_core::native::NativeWindow;

use crate::gpu::Gpu;
use crate::shader::{ImageWallpaper, ShaderWallpaper};
use crate::timer::FrameTimer;
use crate::video::{Nv12Planes, YuvWallpaper};
use crate::{RenderError, preferred_format};

/// Content assigned to one monitor.
#[derive(Debug)]
enum Content {
    Image(ImageWallpaper),
    Video(YuvWallpaper),
    Shader(ShaderWallpaper),
}

impl Content {
    /// Content that must be redrawn every tick even without new input.
    ///
    /// Video is not listed: a new frame marks the target dirty, so a 30 fps
    /// source is presented 30 times per second instead of once per loop tick.
    const fn is_animated(&self) -> bool {
        matches!(self, Self::Shader(_))
    }
}

/// A monitor surface plus its current content.
#[derive(Debug)]
struct Target {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    content: Option<Content>,
    /// Set when the content changed and the surface must be redrawn.
    dirty: bool,
    /// Kept to check whether the desktop shell destroyed the window.
    window: Arc<dyn NativeWindow>,
}

/// Creates and drives wallpaper surfaces.
#[derive(Debug)]
pub struct Renderer {
    gpu: Gpu,
    targets: BTreeMap<u64, Target>,
    started: Instant,
    /// GPU frame timing (NFR-3); `None` when the device cannot timestamp.
    timer: Option<FrameTimer>,
    /// Frames presented so far, used to timestamp the first one (NFR-5).
    presented: u64,
}

impl Renderer {
    /// Create a renderer and attach every `(surface handle, window)` pair.
    ///
    /// With no windows nothing GPU-side exists yet: the instance is created on
    /// the first [`Self::attach`]. Creating it eagerly costs ~75 ms on DX12 and
    /// a still-wallpaper start never needs it (NFR-5).
    pub fn new(windows: &[(u64, Arc<dyn NativeWindow>)]) -> Result<Self, RenderError> {
        let mut instance = None;
        let mut surfaces = Vec::new();
        if !windows.is_empty() {
            let created = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::PRIMARY,
                ..Default::default()
            });
            for (key, window) in windows {
                match created.create_surface(Arc::clone(window)) {
                    Ok(surface) => surfaces.push((*key, Arc::clone(window), surface)),
                    Err(error) => {
                        tracing::warn!(
                            key,
                            %error,
                            "failed to create a GPU surface; skipping monitor"
                        );
                    }
                }
            }
            instance = Some(created);
        }

        // Defer adapter/device creation until a surface exists, so a daemon
        // started with no windows (the common case) never creates a device that
        // has to be thrown away later. Surfaces passed in here are configured
        // eagerly from a freshly created device.
        let gpu = if surfaces.is_empty() {
            // No window yet: keep no GPU resources at all. A still wallpaper
            // is painted by the platform backend and never needs a device.
            Gpu::new()?
        } else {
            // `surfaces` is only non-empty when the instance was created above.
            let instance = instance.unwrap_or_else(|| {
                wgpu::Instance::new(&wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::PRIMARY,
                    ..Default::default()
                })
            });
            let compatible = surfaces.first().map(|(_, _, surface)| surface);
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter: false,
                    compatible_surface: compatible,
                }))
                .ok_or_else(|| {
                    RenderError::NoAdapter("no adapter can drive the requested surface".to_owned())
                })?;
            let features = crate::gpu::requested_features(&adapter);
            let (device, queue) = pollster::block_on(adapter.request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("lwengine"),
                    required_features: features,
                    // NFR-4: the default allocator policy reserves large
                    // device-memory blocks (~192 MB measured at 1080p on an
                    // integrated GPU). A wallpaper needs low memory far more
                    // than peak throughput, so ask for small blocks.
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    ..Default::default()
                },
                None,
            ))
            .map_err(|error| RenderError::Device(error.to_string()))?;
            Gpu::from_parts(instance, adapter, device, queue)
        };
        let mut targets = BTreeMap::new();
        for (key, window, surface) in surfaces {
            match configure_surface(gpu.adapter(), &surface, window.size()) {
                Ok(config) => {
                    surface.configure(gpu.device(), &config);
                    targets.insert(
                        key,
                        Target {
                            surface,
                            config,
                            content: None,
                            dirty: true,
                            window,
                        },
                    );
                }
                Err(error) => {
                    tracing::warn!(key, %error, "failed to configure a GPU surface");
                }
            }
        }

        let info = gpu.adapter_info();
        tracing::info!(
            adapter = %info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            targets = targets.len(),
            "GPU renderer ready"
        );

        let timer = gpu
            .has_device()
            .then(|| FrameTimer::new(gpu.device(), gpu.queue()))
            .flatten();
        Ok(Self {
            gpu,
            targets,
            started: Instant::now(),
            timer,
            presented: 0,
        })
    }

    /// Add or replace the surface for `key`.
    ///
    /// The adapter chosen before this window existed may not be able to present
    /// to it; in that case the renderer rebinds to a compatible adapter. Existing
    /// targets then have to reconfigure their surfaces and lose their content,
    /// so callers re-upload everything they had applied.
    pub fn attach(&mut self, key: u64, window: Arc<dyn NativeWindow>) -> Result<(), RenderError> {
        let surface = self
            .gpu
            .instance()
            .create_surface(Arc::clone(&window))
            .map_err(|error| RenderError::Surface(error.to_string()))?;

        // The first attach creates the (single) device from this surface, so
        // no probe device is ever thrown away. A later attach rebinds only if
        // the current adapter cannot present to the new surface.
        if self.gpu.ensure_device(&surface)? {
            reset_targets(&self.gpu, &mut self.targets);
            // The device (and with it the timestamp query set) was replaced.
            self.timer = FrameTimer::new(self.gpu.device(), self.gpu.queue());
        }

        let config = configure_surface(self.gpu.adapter(), &surface, window.size())?;
        // A surface that is never configured panics on the first present
        // ("Surface is not configured for presentation").
        surface.configure(self.gpu.device(), &config);
        self.targets.insert(
            key,
            Target {
                surface,
                config,
                content: None,
                dirty: true,
                window,
            },
        );
        Ok(())
    }

    /// Drop the surface for `key` (must happen before the window is destroyed).
    pub fn detach(&mut self, key: u64) {
        self.targets.remove(&key);
    }

    pub fn detach_all(&mut self) {
        self.targets.clear();
    }

    /// Drop every surface and the GPU device when no monitor needs the GPU.
    ///
    /// Called after still images are painted by the platform backend: the GPU
    /// device costs a fixed amount of driver memory (a few hundred MB on some
    /// integrated GPUs), so it does not stay alive for content that never uses
    /// it. Returns `true` when a device was released.
    pub fn release_gpu_if_idle(&mut self) -> bool {
        if self.targets.values().any(|target| target.content.is_some()) {
            return false;
        }
        let had_device = self.gpu.has_device();
        self.targets.clear();
        self.timer = None;
        self.gpu.release_device();
        if had_device {
            tracing::info!("released the GPU device; no content needs it");
        }
        had_device
    }

    pub fn has_target(&self, key: u64) -> bool {
        self.targets.contains_key(&key)
    }

    /// True when the target exists and has content to draw.
    ///
    /// Differs from [`Self::has_target`] after [`Self::clear`], which keeps the
    /// surface but drops its content.
    pub fn has_content(&self, key: u64) -> bool {
        self.targets
            .get(&key)
            .is_some_and(|target| target.content.is_some())
    }

    pub fn target_size(&self, key: u64) -> Option<(u32, u32)> {
        self.targets
            .get(&key)
            .map(|target| (target.config.width, target.config.height))
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.gpu.adapter_info()
    }

    /// Raw D3D12 device pointer (if the active adapter is DX12), for zero-copy
    /// decode. Returns `None` otherwise.
    #[cfg(windows)]
    pub fn raw_d3d12_device(&self) -> Option<isize> {
        self.gpu.raw_d3d12_device()
    }

    #[cfg(not(windows))]
    pub fn raw_d3d12_device(&self) -> Option<isize> {
        None
    }

    /// True when at least one target needs a new frame every tick.
    pub fn has_animation(&self) -> bool {
        self.targets
            .values()
            .any(|target| target.content.as_ref().is_some_and(Content::is_animated))
    }

    /// Averaged GPU time per presented frame, in milliseconds (NFR-3).
    ///
    /// `None` until the first measurement lands, and on devices without
    /// timestamp support. A still image never reaches this path: it is painted
    /// by the platform backend and only falls back to the GPU where the OS has
    /// no wallpaper API.
    pub fn gpu_frame_ms(&self) -> Option<f32> {
        self.timer.as_ref().and_then(FrameTimer::average_ms)
    }

    /// Slowest presented frame, in milliseconds (NFR-3).
    pub fn gpu_frame_worst_ms(&self) -> Option<f32> {
        self.timer.as_ref().and_then(FrameTimer::worst_ms)
    }

    /// Frames presented since the renderer was created (NFR-5).
    pub fn presented_frames(&self) -> u64 {
        self.presented
    }

    /// Upload an image and make it the content of `key`.
    pub fn set_image(
        &mut self,
        key: u64,
        source_size: (u32, u32),
        rgba: &[u8],
        fit: Fit,
    ) -> Result<(), RenderError> {
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        let image = ImageWallpaper::new(
            self.gpu.device(),
            self.gpu.queue(),
            target.config.format,
            source_size,
            rgba,
            fit,
            (target.config.width, target.config.height),
        )?;
        target.content = Some(Content::Image(image));
        target.dirty = true;
        Ok(())
    }

    /// Upload a new frame, reusing the existing texture when the size matches.
    ///
    /// Video playback goes through here: one write per frame, no texture or
    /// bind-group churn.
    pub fn update_image(
        &mut self,
        key: u64,
        source_size: (u32, u32),
        rgba: &[u8],
        fit: Fit,
    ) -> Result<(), RenderError> {
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        if let Some(Content::Image(image)) = target.content.as_mut() {
            if image.fit == fit && image.update(self.gpu.queue(), source_size, rgba) {
                target.dirty = true;
                return Ok(());
            }
        }
        self.set_image(key, source_size, rgba, fit)
    }

    /// Upload an NV12 frame and make it the content of `key`.
    ///
    /// Video goes through here so the YUV→RGB conversion stays on the GPU: the
    /// CPU only copies the pipe payload into two small plane textures.
    pub fn set_video(
        &mut self,
        key: u64,
        frame: Nv12Planes<'_>,
        fit: Fit,
    ) -> Result<(), RenderError> {
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        let video = YuvWallpaper::new(
            self.gpu.device(),
            self.gpu.queue(),
            target.config.format,
            frame,
            fit,
            (target.config.width, target.config.height),
        )?;
        target.content = Some(Content::Video(video));
        target.dirty = true;
        Ok(())
    }

    /// Upload a new NV12 frame, reusing the existing planes when the size
    /// matches. This is the per-frame path for video playback.
    pub fn update_video(
        &mut self,
        key: u64,
        frame: Nv12Planes<'_>,
        fit: Fit,
    ) -> Result<(), RenderError> {
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        if let Some(Content::Video(video)) = target.content.as_mut() {
            if video.fit == fit && video.update(self.gpu.queue(), frame) {
                target.dirty = true;
                return Ok(());
            }
        }
        self.set_video(key, frame, fit)
    }

    /// Import a shared (zero-copy) NV12 frame and make it the content of `key`.
    pub fn set_video_shared(
        &mut self,
        key: u64,
        width: u32,
        height: u32,
        handle: isize,
        resource_ptr: isize,
        fit: Fit,
    ) -> Result<(), RenderError> {
        let texture = if resource_ptr != 0 {
            crate::shared::import_raw_d3d12_texture(self.gpu.device(), width, height, resource_ptr)?
        } else {
            crate::shared::import_shared_texture(self.gpu.device(), width, height, handle)?
        };
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        let target_size = (target.config.width, target.config.height);
        let format = target.config.format;
        let mut texture = Some(texture);
        let reused = if let Some(Content::Video(video)) = target.content.as_mut() {
            if video.shared.is_some() && video.source_size == (width, height) {
                if let Some(t) = texture.take() {
                    video.update_shared_texture(
                        self.gpu.device(),
                        self.gpu.queue(),
                        t,
                        (width, height),
                        fit,
                        target_size,
                    )
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if reused {
            target.dirty = true;
            return Ok(());
        }
        let texture = texture.expect("texture not consumed");
        let video = YuvWallpaper::from_shared(
            self.gpu.device(),
            self.gpu.queue(),
            format,
            texture,
            (width, height),
            fit,
            target_size,
        )?;
        target.content = Some(Content::Video(video));
        target.dirty = true;
        Ok(())
    }

    /// Compile `source` and make it the content of `key`.
    ///
    /// On failure the previous content is kept, which makes shader hot-reload
    /// safe: a typo in the file never blanks the desktop.
    pub fn set_shader(&mut self, key: u64, source: &str) -> Result<(), RenderError> {
        let target = self
            .targets
            .get_mut(&key)
            .ok_or(RenderError::UnknownTarget(key))?;
        let shader = ShaderWallpaper::new(self.gpu.device(), target.config.format, source)?;
        target.content = Some(Content::Shader(shader));
        target.dirty = true;
        Ok(())
    }

    /// Remove content from a monitor (leaves the last frame on screen).
    pub fn clear(&mut self, key: u64) {
        if let Some(target) = self.targets.get_mut(&key) {
            target.content = None;
        }
    }

    /// Resize one surface, e.g. after a display mode change.
    pub fn resize(&mut self, key: u64, size: (u32, u32)) -> Result<(), RenderError> {
        let Some(target) = self.targets.get_mut(&key) else {
            return Err(RenderError::UnknownTarget(key));
        };
        if !target.window.is_alive() {
            // The shell destroyed the window; the daemon rebuilds the surface.
            return Ok(());
        }
        let size = (size.0.max(1), size.1.max(1));
        target.config.width = size.0;
        target.config.height = size.1;
        target.surface.configure(self.gpu.device(), &target.config);
        target.dirty = true;
        if let Some(Content::Image(image)) = &target.content {
            image.resize(self.gpu.queue(), size);
        }
        if let Some(Content::Video(video)) = &target.content {
            video.resize(self.gpu.queue(), size);
        }
        Ok(())
    }

    /// Draw one frame for `key`.
    ///
    /// Lost or outdated surfaces are reconfigured and the frame is skipped; the
    /// caller can try again on the next tick.
    pub fn render(&mut self, key: u64) -> Result<(), RenderError> {
        let Some(target) = self.targets.get_mut(&key) else {
            return Err(RenderError::UnknownTarget(key));
        };
        let Some(content) = target.content.as_ref() else {
            return Ok(());
        };
        if !target.window.is_alive() {
            // Explorer destroyed the window with the old shell; configuring or
            // presenting now would be a wgpu validation error. The daemon sees
            // the shell restart and rebuilds the surface.
            return Ok(());
        }

        let output = match target.surface.get_current_texture() {
            Ok(output) => output,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                if target.window.is_alive() {
                    target.surface.configure(self.gpu.device(), &target.config);
                }
                return Ok(());
            }
            Err(wgpu::SurfaceError::Timeout) => return Ok(()),
            Err(wgpu::SurfaceError::OutOfMemory) => {
                return Err(RenderError::Surface("surface ran out of memory".to_owned()));
            }
            Err(wgpu::SurfaceError::Other) => return Ok(()),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let size = (target.config.width, target.config.height);
        // Take the timer out so `draw` can borrow it mutably while the target is
        // borrowed; it goes back right after the present.
        let mut timer = self.timer.take();
        match content {
            Content::Image(image) => {
                image.draw(self.gpu.device(), self.gpu.queue(), &view);
            }
            Content::Video(video) => {
                video.draw(self.gpu.device(), self.gpu.queue(), &view, timer.as_mut());
            }
            Content::Shader(shader) => {
                shader.draw(
                    self.gpu.device(),
                    self.gpu.queue(),
                    &view,
                    self.started.elapsed().as_secs_f32(),
                    size,
                    timer.as_mut(),
                );
            }
        }
        output.present();
        self.presented += 1;
        self.timer = timer;
        Ok(())
    }

    /// Draw every target that has content.
    pub fn render_all(&mut self) {
        let keys: Vec<u64> = self
            .targets
            .iter()
            .filter(|(_, target)| {
                target.dirty || target.content.as_ref().is_some_and(Content::is_animated)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            if let Some(target) = self.targets.get_mut(&key) {
                target.dirty = false;
            }
            if let Err(error) = self.render(key) {
                tracing::warn!(key, %error, "failed to render a monitor");
            }
        }
    }
}

/// Reconfigure every target on the current device and drop its content.
///
/// Content holds textures and pipelines created with the previous device, so
/// it must be rebuilt after [`Gpu::rebind`].
fn reset_targets(gpu: &Gpu, targets: &mut BTreeMap<u64, Target>) {
    for target in targets.values_mut() {
        match configure_surface(
            gpu.adapter(),
            &target.surface,
            (target.config.width, target.config.height),
        ) {
            Ok(config) => {
                target.surface.configure(gpu.device(), &config);
                target.config = config;
            }
            Err(error) => tracing::warn!(%error, "failed to reconfigure a GPU surface"),
        }
        target.content = None;
    }
}

fn configure_surface(
    adapter: &wgpu::Adapter,
    surface: &wgpu::Surface<'static>,
    size: (u32, u32),
) -> Result<wgpu::SurfaceConfiguration, RenderError> {
    let capabilities = surface.get_capabilities(adapter);
    if capabilities.formats.is_empty() {
        return Err(RenderError::Surface(
            "surface advertises no texture formats".to_owned(),
        ));
    }
    let format = preferred_format(&capabilities.formats);
    // Prefer Mailbox when the driver offers it: it keeps the latest frame
    // without blocking on vsync, which on some drivers busy-waits and burns
    // CPU on the render thread. Fall back to Fifo (vsync) otherwise.
    let present_mode = if capabilities
        .present_modes
        .contains(&wgpu::PresentMode::Mailbox)
    {
        wgpu::PresentMode::Mailbox
    } else if capabilities
        .present_modes
        .contains(&wgpu::PresentMode::Fifo)
    {
        wgpu::PresentMode::Fifo
    } else {
        capabilities
            .present_modes
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::AutoVsync)
    };
    Ok(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: size.0.max(1),
        height: size.1.max(1),
        present_mode,
        alpha_mode: capabilities
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto),
        view_formats: Vec::new(),
        // The backend allocates `latency + 1` swap-chain images. Lowering this
        // to 1 was measured and saved no RSS while video played (163,2 vs
        // 163,1 MB), so the extra image stays: it costs no CPU and keeps a
        // present from blocking on a slow frame. See `docs/benchmarks.md`.
        desired_maximum_frame_latency: 2,
    })
}
