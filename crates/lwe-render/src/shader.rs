// Shader wallpapers (single pass).
//
// A user shader must declare:
//   * `@group(0) @binding(0) var<uniform> globals: Globals;`
//     with `struct Globals { time: f32, width: f32, height: f32, _pad: f32 }`
//   * `@vertex fn vs_main(...)` covering the clip-space quad/triangle
//   * `@fragment fn fs_main(...) -> @location(0) vec4<f32>`
//
// Sources are validated with naga before pipeline creation so a broken
// hot-reload keeps the previous shader instead of taking down the daemon.

use lwe_core::config::Fit;

use crate::RenderError;
use crate::fit_transform;
use crate::timer::FrameTimer;

/// Shader compiled into the binary, selectable as `shader:plasma`.
pub const BUILTIN_PLASMA: &str = include_str!("plasma.wgsl");

/// Resolve a built-in shader name (`plasma`). Returns `None` for file paths.
pub fn builtin_shader(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "plasma" => Some(BUILTIN_PLASMA),
        _ => None,
    }
}

/// Parse WGSL and report readable errors without touching the GPU.
pub fn validate_wgsl(source: &str) -> Result<(), String> {
    naga::front::wgsl::parse_str(source)
        .map(|_| ())
        .map_err(|error| error.emit_to_string(source))
}

/// A compiled shader wallpaper for one monitor.
#[derive(Debug)]
pub struct ShaderWallpaper {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    globals: wgpu::Buffer,
}

impl ShaderWallpaper {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        source: &str,
    ) -> Result<Self, RenderError> {
        validate_wgsl(source).map_err(|message| RenderError::Shader {
            message: message.trim().to_owned(),
        })?;

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shader.wallpaper"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shader.globals.layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shader.globals"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shader.globals.bind_group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shader.pipeline.layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shader.pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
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

        Ok(Self {
            pipeline,
            bind_group,
            globals,
        })
    }

    /// Draw one frame. `time` is seconds since the wallpaper started.
    pub fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        time: f32,
        size: (u32, u32),
        mut timer: Option<&mut FrameTimer>,
    ) {
        let globals = [time, size.0 as f32, size.1 as f32, 0.0];
        queue.write_buffer(&self.globals, 0, bytemuck::cast_slice(&globals));

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("shader.encoder"),
        });
        let measured = timer
            .as_mut()
            .map(|timer| timer.begin(&mut encoder))
            .unwrap_or(false);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shader.pass"),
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
        if measured {
            if let Some(timer) = timer.as_mut() {
                timer.end(&mut encoder);
            }
        }
        queue.submit(Some(encoder.finish()));
        if let Some(timer) = timer.as_mut() {
            timer.after_submit(device);
        }
    }
}

/// RGBA8 texture input bound at `@group(1)` for shader wallpapers (FR-2.4).
#[derive(Debug, Clone, Copy)]
pub struct ShaderTextureInput<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

/// A compiled multi-pass shader wallpaper (FR-2.4).
///
/// Each pass reads `@group(0) @binding(0)` (`Globals`). Passes after the first
/// also read the previous pass's output at `@group(1) @binding(0)` (`sampler`)
/// and `@group(1) @binding(1)` (`texture_2d<f32>`). The final pass renders
/// directly to the swapchain view.
#[derive(Debug)]
pub struct MultiPassShader {
    pipelines: Vec<wgpu::RenderPipeline>,
    globals_bind_group: wgpu::BindGroup,
    globals: wgpu::Buffer,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    intermediates: Vec<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup)>,
}

impl MultiPassShader {
    /// Compile a sequence of WGSL passes. Requires at least one pass.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        sources: &[&str],
    ) -> Result<Self, RenderError> {
        if sources.is_empty() {
            return Err(RenderError::Shader {
                message: "multi-pass shader requires at least one pass".to_owned(),
            });
        }
        for (index, source) in sources.iter().enumerate() {
            validate_wgsl(source).map_err(|message| RenderError::Shader {
                message: format!("pass {index}: {}", message.trim()),
            })?;
        }

        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("multipass.globals.layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("multipass.input.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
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
            ],
        });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("multipass.globals"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("multipass.globals.bind_group"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("multipass.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let layout_first = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("multipass.layout.first"),
            bind_group_layouts: &[&globals_layout],
            push_constant_ranges: &[],
        });
        let layout_next = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("multipass.layout.next"),
            bind_group_layouts: &[&globals_layout, &tex_layout],
            push_constant_ranges: &[],
        });

        let mut pipelines = Vec::with_capacity(sources.len());
        for (index, source) in sources.iter().enumerate() {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("multipass.module"),
                source: wgpu::ShaderSource::Wgsl((*source).into()),
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("multipass.pipeline"),
                layout: Some(if index == 0 {
                    &layout_first
                } else {
                    &layout_next
                }),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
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
            pipelines.push(pipeline);
        }

        Ok(Self {
            pipelines,
            globals_bind_group,
            globals,
            tex_layout,
            sampler,
            format,
            size: (0, 0),
            intermediates: Vec::new(),
        })
    }

    /// Number of compiled passes.
    pub fn pass_count(&self) -> usize {
        self.pipelines.len()
    }

    fn ensure_intermediates(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        let needed = self.pipelines.len().saturating_sub(1);
        if needed == 0 || (self.size == size && self.intermediates.len() == needed) {
            return;
        }
        self.intermediates.clear();
        let w = size.0.max(1);
        let h = size.1.max(1);
        for _ in 0..needed {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("multipass.intermediate"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("multipass.intermediate.bind_group"),
                layout: &self.tex_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
            self.intermediates.push((texture, view, bind_group));
        }
        self.size = (w, h);
    }

    /// Execute every pass in order, presenting the final pass into `view`.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        time: f32,
        size: (u32, u32),
        mut timer: Option<&mut FrameTimer>,
    ) {
        self.ensure_intermediates(device, size);
        let globals = [time, size.0 as f32, size.1 as f32, 0.0];
        queue.write_buffer(&self.globals, 0, bytemuck::cast_slice(&globals));

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("multipass.encoder"),
        });
        let measured = timer
            .as_mut()
            .map(|timer| timer.begin(&mut encoder))
            .unwrap_or(false);
        let last = self.pipelines.len() - 1;
        for (index, pipeline) in self.pipelines.iter().enumerate() {
            let target = if index == last {
                view
            } else {
                &self.intermediates[index].1
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("multipass.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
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
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.globals_bind_group, &[]);
            if index > 0 {
                pass.set_bind_group(1, &self.intermediates[index - 1].2, &[]);
            }
            pass.draw(0..3, 0..1);
        }
        if measured {
            if let Some(timer) = timer.as_mut() {
                timer.end(&mut encoder);
            }
        }
        queue.submit(Some(encoder.finish()));
        if let Some(timer) = timer.as_mut() {
            timer.after_submit(device);
        }
    }
}

/// Image quad drawing shared by every monitor, independent of source size.
#[derive(Debug)]
pub struct ImageWallpaper {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    transform: wgpu::Buffer,
    /// Kept so video frames can be written into the existing texture instead of
    /// allocating a new one per frame (INV-5).
    texture: wgpu::Texture,
    pub source_size: (u32, u32),
    pub target_size: (u32, u32),
    pub fit: Fit,
}

impl ImageWallpaper {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        rgba: &[u8],
        fit: Fit,
        target_size: (u32, u32),
    ) -> Result<Self, RenderError> {
        let expected = size
            .0
            .checked_mul(size.1)
            .and_then(|pixels| pixels.checked_mul(4))
            .map(|bytes| bytes as usize);
        if expected != Some(rgba.len()) {
            return Err(RenderError::Upload(format!(
                "expected {} bytes for {}x{} RGBA, got {}",
                expected.unwrap_or(0),
                size.0,
                size.1,
                rgba.len()
            )));
        }
        let max = device.limits().max_texture_dimension_2d;
        if size.0 > max || size.1 > max {
            return Err(RenderError::Upload(format!(
                "image {}x{} exceeds the GPU limit of {max}",
                size.0, size.1
            )));
        }

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image.source"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 * 4),
                rows_per_image: Some(size.1),
            },
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::include_wgsl!("image.wgsl"));
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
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
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let transform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image.transform"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(
            &transform,
            0,
            bytemuck::cast_slice(&fit_transform(fit, size, target_size).to_uniform()),
        );

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image.bind_group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: transform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("image.pipeline.layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("image.pipeline"),
            layout: Some(&layout),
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

        Ok(Self {
            pipeline,
            bind_group,
            transform,
            texture,
            source_size: size,
            target_size,
            fit,
        })
    }

    /// Overwrite the texture with a new frame of the same size.
    ///
    /// Returns `false` when `size` differs from the current source, in which
    /// case the caller must build a new [`ImageWallpaper`].
    pub fn update(&self, queue: &wgpu::Queue, size: (u32, u32), rgba: &[u8]) -> bool {
        if size != self.source_size {
            return false;
        }
        let expected = size
            .0
            .checked_mul(size.1)
            .and_then(|pixels| pixels.checked_mul(4))
            .map(|bytes| bytes as usize);
        if expected != Some(rgba.len()) {
            return false;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 * 4),
                rows_per_image: Some(size.1),
            },
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Recompute the transform after a resize, keeping the same source.
    pub fn resize(&self, queue: &wgpu::Queue, target_size: (u32, u32)) {
        queue.write_buffer(
            &self.transform,
            0,
            bytemuck::cast_slice(
                &fit_transform(self.fit, self.source_size, target_size).to_uniform(),
            ),
        );
    }

    pub fn draw(&self, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("image.encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("image.pass"),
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
            pass.draw(0..6, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }
}
