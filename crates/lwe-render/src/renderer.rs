//! Owns one wgpu surface per monitor and draws the assigned content.
//!
//! The renderer borrows native windows through [`lwe_core::native::NativeWindow`],
//! never OS types. Surfaces are created from the backend-owned window handle and
//! dropped before the backend destroys the window.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

/// One crossfade in progress (FR-1.6).
#[derive(Debug)]
struct Fade {
    started: Instant,
    duration: Duration,
    /// Offscreen layers, created on the first blended frame.
    layers: Option<FadeLayers>,
}

/// Offscreen render targets and the blend pipeline for one crossfade.
#[derive(Debug)]
struct FadeLayers {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    old_view: wgpu::TextureView,
    new_view: wgpu::TextureView,
    _old_tex: wgpu::Texture,
    _new_tex: wgpu::Texture,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

impl FadeLayers {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: (u32, u32)) -> Self {
        let make = |label: &str| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.0.max(1),
                    height: size.1.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        };
        let (old_tex, old_view) = make("crossfade.old");
        let (new_tex, new_view) = make("crossfade.new");

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("crossfade.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("crossfade.params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crossfade.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("crossfade.bind_group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&old_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&new_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("crossfade.wgsl"));
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("crossfade.pipeline.layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("crossfade.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        Self {
            pipeline,
            bind_group,
            uniform,
            old_view,
            new_view,
            _old_tex: old_tex,
            _new_tex: new_tex,
            size,
            format,
        }
    }

    fn composite(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        factor: f32,
        view: &wgpu::TextureView,
    ) {
        let values: [f32; 4] = [factor.clamp(0.0, 1.0), 0.0, 0.0, 0.0];
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&values));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("crossfade.encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("crossfade.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }
}

/// Draw one content layer into `view`.
fn draw_content(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    content: &Content,
    view: &wgpu::TextureView,
    time: f32,
    size: (u32, u32),
    timer: Option<&mut FrameTimer>,
) {
    match content {
        Content::Image(image) => image.draw(device, queue, view),
        Content::Video(video) => video.draw(device, queue, view, timer),
        Content::Shader(shader) => shader.draw(device, queue, view, time, size, timer),
    }
}

/// Replace a target's content, starting a crossfade when one was requested.
fn install_content(target: &mut Target, content: Content, crossfade: Duration) {
    let replaced = target.content.replace(content);
    if target.pending_fade && !crossfade.is_zero() {
        if let Some(previous) = replaced {
            target.previous = Some(previous);
            target.fade = Some(Fade {
                started: Instant::now(),
                duration: crossfade,
                layers: None,
            });
        }
    } else {
        target.previous = None;
        target.fade = None;
    }
    target.pending_fade = false;
    target.dirty = true;
}

/// Imported double-buffered frame tap shared with WacOS.
#[derive(Debug)]
struct FrameTapBinding {
    key: u64,
    width: u32,
    height: u32,
    slots: [wgpu::Texture; 2],
    /// Sequence the next copy should use; slot is `desired_seq % 2`.
    desired_seq: u64,
    /// Set after the copy was queued for `desired_seq` this frame.
    copied: Option<u64>,
}

/// A monitor surface plus its current content.
#[derive(Debug)]
struct Target {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    content: Option<Content>,
    /// Content being faded out (FR-1.6).
    previous: Option<Content>,
    /// Active crossfade, if any.
    fade: Option<Fade>,
    /// Set by [`Renderer::begin_transition`]: the next content fades in.
    pending_fade: bool,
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
    /// Crossfade duration between contents (FR-1.6); zero disables it.
    crossfade: Duration,
    /// Cross-process frame tap ring, when the platform publishes one.
    frame_tap: Option<FrameTapBinding>,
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
                            previous: None,
                            fade: None,
                            pending_fade: false,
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
            crossfade: Duration::ZERO,
            frame_tap: None,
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
            // The device (and with it the timestamp query set and imported
            // frame tap textures) was replaced.
            self.timer = FrameTimer::new(self.gpu.device(), self.gpu.queue());
            self.frame_tap = None;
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
                previous: None,
                fade: None,
                pending_fade: false,
                dirty: true,
                window,
            },
        );
        Ok(())
    }

    /// Drop the surface for `key` (must happen before the window is destroyed).
    pub fn detach(&mut self, key: u64) {
        self.targets.remove(&key);
        if self.frame_tap.as_ref().is_some_and(|tap| tap.key == key) {
            self.frame_tap = None;
        }
    }

    pub fn detach_all(&mut self) {
        self.targets.clear();
        self.frame_tap = None;
    }

    /// Import both named BGRA8 slots of the cross-process frame tap for `key`.
    pub fn set_frame_tap(
        &mut self,
        key: u64,
        width: u32,
        height: u32,
        slot_names: [&str; 2],
    ) -> Result<(), RenderError> {
        if let Some(existing) = self.frame_tap.as_ref()
            && existing.key == key
            && existing.width == width
            && existing.height == height
        {
            return Ok(());
        }
        let first = crate::shared::import_named_shared_bgra_texture(
            self.gpu.device(),
            width,
            height,
            slot_names[0],
        )?;
        let second = crate::shared::import_named_shared_bgra_texture(
            self.gpu.device(),
            width,
            height,
            slot_names[1],
        )?;
        self.frame_tap = Some(FrameTapBinding {
            key,
            width,
            height,
            slots: [first, second],
            desired_seq: 0,
            copied: None,
        });
        Ok(())
    }

    /// Detach the frame tap without touching the shared textures.
    pub fn clear_frame_tap(&mut self) {
        self.frame_tap = None;
    }

    /// Set the monotonically increasing sequence for the next frame copy.
    pub fn set_frame_tap_sequence(&mut self, sequence: u64) {
        if let Some(tap) = self.frame_tap.as_mut() {
            tap.desired_seq = sequence;
            tap.copied = None;
        }
    }

    /// Take the sequence copied since the last call, if any.
    pub fn take_frame_tap_copied(&mut self) -> Option<u64> {
        self.frame_tap.as_mut().and_then(|tap| tap.copied.take())
    }

    /// Set the crossfade duration used from now on (FR-1.6).
    ///
    /// `Duration::ZERO` disables crossfading (hard cut).
    pub fn set_crossfade(&mut self, duration: Duration) {
        self.crossfade = duration;
    }

    /// Mark the next content installed on `key` as a crossfade from the current
    /// content (FR-1.6).
    ///
    /// Does nothing when crossfade is disabled or the target shows no content
    /// (nothing to fade out).
    pub fn begin_transition(&mut self, key: u64) {
        if self.crossfade.is_zero() {
            return;
        }
        if let Some(target) = self.targets.get_mut(&key) {
            if target.content.is_some() {
                target.pending_fade = true;
                tracing::debug!(key, "crossfade queued for the next content");
            }
        }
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
        self.frame_tap = None;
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

    /// True when the target has content and its next install is queued to fade
    /// in, or a crossfade is currently running (FR-1.6).
    pub fn transition_active(&self, key: u64) -> bool {
        self.targets
            .get(&key)
            .is_some_and(|target| target.pending_fade || target.fade.is_some())
    }

    /// True while a crossfade on `key` has not reached its end time yet.
    pub fn is_fading(&self, key: u64) -> bool {
        self.targets.get(&key).is_some_and(|target| {
            target
                .fade
                .as_ref()
                .is_some_and(|fade| fade.started.elapsed() < fade.duration)
        })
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
        self.targets.values().any(|target| {
            target.fade.is_some() || target.content.as_ref().is_some_and(Content::is_animated)
        })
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
        install_content(target, Content::Image(image), self.crossfade);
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
            if !target.pending_fade
                && image.fit == fit
                && image.update(self.gpu.queue(), source_size, rgba)
            {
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
        install_content(target, Content::Video(video), self.crossfade);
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
            if !target.pending_fade && video.fit == fit && video.update(self.gpu.queue(), frame) {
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
            if !target.pending_fade
                && video.shared.is_some()
                && video.source_size == (width, height)
            {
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
        install_content(target, Content::Video(video), self.crossfade);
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
        install_content(target, Content::Shader(shader), self.crossfade);
        Ok(())
    }

    /// Remove content from a monitor (leaves the last frame on screen).
    pub fn clear(&mut self, key: u64) {
        if let Some(target) = self.targets.get_mut(&key) {
            target.content = None;
            target.previous = None;
            target.fade = None;
            target.pending_fade = false;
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
        for content in [target.content.as_ref(), target.previous.as_ref()]
            .into_iter()
            .flatten()
        {
            match content {
                Content::Image(image) => image.resize(self.gpu.queue(), size),
                Content::Video(video) => video.resize(self.gpu.queue(), size),
                Content::Shader(_) => {}
            }
        }
        if let Some(fade) = target.fade.as_mut() {
            // Offscreen layers are sized to the surface; rebuild them lazily.
            fade.layers = None;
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
        if target.content.is_none() {
            return Ok(());
        }
        if !target.window.is_alive() {
            // Explorer destroyed the window with the old shell; configuring or
            // presenting now would be a wgpu validation error. The daemon sees
            // the shell restart and rebuilds the surface.
            return Ok(());
        }
        // A finished crossfade drops the outgoing layer (FR-1.6).
        if target
            .fade
            .as_ref()
            .is_some_and(|fade| fade.started.elapsed() >= fade.duration)
        {
            target.fade = None;
            target.previous = None;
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
        let format = target.config.format;
        let started = self.started.elapsed().as_secs_f32();
        // Take the timer out so `draw` can borrow it mutably while the target is
        // borrowed; it goes back right after the present.
        let mut timer = self.timer.take();

        let fading = target
            .fade
            .as_ref()
            .map(|fade| fade_factor(fade.started.elapsed(), fade.duration));
        if let (Some(factor), Some(fade), Some(previous), Some(content)) = (
            fading,
            target.fade.as_mut(),
            target.previous.as_ref(),
            target.content.as_ref(),
        ) && factor < 1.0
        {
            let layers = match fade.layers.as_ref() {
                Some(layers) if layers.size == size && layers.format == format => layers,
                _ => fade
                    .layers
                    .insert(FadeLayers::new(self.gpu.device(), format, size)),
            };
            // The outgoing layer is drawn without GPU timing so the sample
            // still reports the cost of the incoming content.
            draw_content(
                self.gpu.device(),
                self.gpu.queue(),
                previous,
                &layers.old_view,
                started,
                size,
                None,
            );
            draw_content(
                self.gpu.device(),
                self.gpu.queue(),
                content,
                &layers.new_view,
                started,
                size,
                timer.as_mut(),
            );
            layers.composite(self.gpu.device(), self.gpu.queue(), factor, &view);
            copy_to_frame_tap(
                &self.gpu,
                &mut self.frame_tap,
                key,
                &output.texture,
                size,
                format,
            );
            output.present();
            self.presented += 1;
            self.timer = timer;
            return Ok(());
        }

        let content = target
            .content
            .as_ref()
            .expect("content checked before presenting");
        draw_content(
            self.gpu.device(),
            self.gpu.queue(),
            content,
            &view,
            started,
            size,
            timer.as_mut(),
        );
        copy_to_frame_tap(
            &self.gpu,
            &mut self.frame_tap,
            key,
            &output.texture,
            size,
            format,
        );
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
                target.dirty
                    || target.fade.is_some()
                    || target.content.as_ref().is_some_and(Content::is_animated)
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

/// Queue a copy of the presented frame into the alternate frame tap slot.
///
/// Runs after the content draw was submitted and before `present`, so the copy
/// sees the finished surface frame. `copied` is only set when a copy was really
/// queued; the daemon publishes that sequence only then.
fn copy_to_frame_tap(
    gpu: &Gpu,
    tap: &mut Option<FrameTapBinding>,
    key: u64,
    source: &wgpu::Texture,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) {
    let Some(tap) = tap.as_mut() else {
        return;
    };
    if tap.key != key || tap.width != size.0 || tap.height != size.1 {
        return;
    }
    // The tap stores BGRA8 bytes; copies may differ only in sRGB-ness.
    if format.remove_srgb_suffix() != wgpu::TextureFormat::Bgra8Unorm {
        return;
    }
    let Some(sequence) = (tap.desired_seq != 0).then_some(tap.desired_seq) else {
        return;
    };
    let slot = &tap.slots[(sequence % 2) as usize];
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("frame_tap.copy"),
        });
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: source,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: slot,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue().submit(Some(encoder.finish()));
    tap.copied = Some(sequence);
}

/// Crossfade progress in `[0, 1]` for `elapsed / duration` (FR-1.6).
fn fade_factor(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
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
        target.previous = None;
        target.fade = None;
        target.pending_fade = false;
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
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_factor_clamps_to_unit_range() {
        assert_eq!(
            fade_factor(Duration::from_millis(0), Duration::from_millis(400)),
            0.0
        );
        let half = fade_factor(Duration::from_millis(100), Duration::from_millis(400));
        assert!((half - 0.25).abs() < 1e-4, "quarter fade was {half}");
        assert_eq!(
            fade_factor(Duration::from_millis(400), Duration::from_millis(400)),
            1.0
        );
        assert_eq!(
            fade_factor(Duration::from_millis(900), Duration::from_millis(400)),
            1.0
        );
        assert_eq!(fade_factor(Duration::from_millis(10), Duration::ZERO), 1.0);
    }

    #[test]
    fn crossfade_shader_is_valid_wgsl() {
        // `new` is a reserved WGSL keyword; catch that without a GPU.
        let module = naga::front::wgsl::parse_str(include_str!("crossfade.wgsl"))
            .expect("crossfade.wgsl must parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("crossfade.wgsl must validate");
    }
}
