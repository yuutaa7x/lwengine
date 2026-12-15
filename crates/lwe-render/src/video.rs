//! NV12 video wallpaper: two GPU planes plus a shader-side colour conversion.
//!
//! Uploading NV12 (1.5 bytes per pixel) instead of RGBA (4 bytes per pixel) cuts
//! both the pipe payload and the write bandwidth by ~60%, and removes the CPU
//! YUV→RGB pass entirely. The shader in `video.wgsl` does the conversion.

use lwe_core::config::Fit;

use crate::RenderError;
use crate::fit::fit_transform;
use crate::timer::FrameTimer;

/// Number of floats in the shader uniform.
const PARAMS_FLOATS: usize = 24;

/// Coefficients for one YUV colour standard (limited/TV range).
struct Matrix {
    y_offset: f32,
    y_scale: f32,
    chroma_offset: f32,
    row_r: [f32; 3],
    row_g: [f32; 3],
    row_b: [f32; 3],
}

/// BT.709 limited range, used for HD content.
const BT709: Matrix = Matrix {
    y_offset: 16.0 / 255.0,
    y_scale: 1.164_384,
    chroma_offset: 128.0 / 255.0,
    row_r: [1.164_384, 0.0, 1.792_741],
    row_g: [1.164_384, -0.213_249, -0.532_909],
    row_b: [1.164_384, 2.112_402, 0.0],
};

/// BT.601 limited range, used for SD content.
const BT601: Matrix = Matrix {
    y_offset: 16.0 / 255.0,
    y_scale: 1.164_384,
    chroma_offset: 128.0 / 255.0,
    row_r: [1.164_384, 0.0, 1.596_027],
    row_g: [1.164_384, -0.391_762, -0.812_968],
    row_b: [1.164_384, 2.017_232, 0.0],
};

/// SD content uses BT.601; everything taller is treated as BT.709.
fn matrix_for(height: u32) -> &'static Matrix {
    if height < 720 { &BT601 } else { &BT709 }
}

/// One NV12 frame: the two plane buffers, already at the decode size.
#[derive(Debug, Clone, Copy)]
pub struct Nv12Planes<'a> {
    pub size: (u32, u32),
    /// `width * height` bytes.
    pub luma: &'a [u8],
    /// `width * height / 2` bytes of interleaved U,V pairs.
    pub chroma: &'a [u8],
}

/// A video frame bound to one monitor surface.
#[derive(Debug)]
pub struct YuvWallpaper {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    params: wgpu::Buffer,
    sampler: wgpu::Sampler,
    /// Plane textures owned by this wallpaper (CPU upload path).
    luma: Option<wgpu::Texture>,
    chroma: Option<wgpu::Texture>,
    /// Imported shared texture (zero-copy path); kept alive for the bind group.
    pub(crate) shared: Option<wgpu::Texture>,
    pub source_size: (u32, u32),
    pub target_size: (u32, u32),
    pub fit: Fit,
}

impl YuvWallpaper {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        frame: Nv12Planes<'_>,
        fit: Fit,
        target_size: (u32, u32),
    ) -> Result<Self, RenderError> {
        let Nv12Planes { size, luma, chroma } = frame;
        if size.0 % 2 != 0 || size.1 % 2 != 0 {
            return Err(RenderError::Upload(format!(
                "NV12 frame {}x{} must have even dimensions",
                size.0, size.1
            )));
        }
        let max = device.limits().max_texture_dimension_2d;
        if size.0 > max || size.1 > max {
            return Err(RenderError::Upload(format!(
                "video {}x{} exceeds the GPU limit of {max}",
                size.0, size.1
            )));
        }
        let expected_luma = size.0 as usize * size.1 as usize;
        let expected_chroma = expected_luma / 2;
        if luma.len() != expected_luma || chroma.len() != expected_chroma {
            return Err(RenderError::Upload(format!(
                "expected {expected_luma}+{expected_chroma} bytes for {}x{} NV12, got {}+{}",
                size.0,
                size.1,
                luma.len(),
                chroma.len()
            )));
        }

        let luma_texture = create_plane(device, "video.luma", size, wgpu::TextureFormat::R8Unorm);
        let chroma_texture = create_plane(
            device,
            "video.chroma",
            (size.0 / 2, size.1 / 2),
            wgpu::TextureFormat::Rg8Unorm,
        );
        write_plane(queue, &luma_texture, size, luma);
        write_plane(queue, &chroma_texture, (size.0 / 2, size.1 / 2), chroma);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video.layout"),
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
                plane_entry(1),
                plane_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video.params"),
            size: (PARAMS_FLOATS * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let values = params_for(fit, size, target_size);
        queue.write_buffer(&params, 0, bytemuck::cast_slice(&values));

        let luma_view = luma_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let chroma_view = chroma_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video.bind_group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&luma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&chroma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video.pipeline.layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video.pipeline"),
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

        Ok(Self {
            pipeline,
            bind_group_layout: layout,
            bind_group,
            params,
            sampler,
            luma: Some(luma_texture),
            chroma: Some(chroma_texture),
            shared: None,
            source_size: size,
            target_size,
            fit,
        })
    }

    /// Build a wallpaper from an already-imported shared NV12 texture.
    ///
    /// The texture is kept alive by this wallpaper; its plane views are bound
    /// directly, so no CPU upload happens.
    pub fn from_shared(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        texture: wgpu::Texture,
        size: (u32, u32),
        fit: Fit,
        target_size: (u32, u32),
    ) -> Result<Self, RenderError> {
        if size.0 % 2 != 0 || size.1 % 2 != 0 {
            return Err(RenderError::Upload(format!(
                "NV12 frame {}x{} must have even dimensions",
                size.0, size.1
            )));
        }
        let luma_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("video.shared.luma"),
            aspect: wgpu::TextureAspect::Plane0,
            ..Default::default()
        });
        let chroma_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("video.shared.chroma"),
            aspect: wgpu::TextureAspect::Plane1,
            ..Default::default()
        });
        let _t_views = std::time::Instant::now();

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video.layout"),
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
                plane_entry(1),
                plane_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video.params"),
            size: (PARAMS_FLOATS * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let values = params_for(fit, size, target_size);
        queue.write_buffer(&params, 0, bytemuck::cast_slice(&values));

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video.bind_group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&luma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&chroma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video.pipeline.layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video.pipeline"),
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

        Ok(Self {
            pipeline,
            bind_group_layout: layout,
            bind_group,
            params,
            sampler,
            luma: None,
            chroma: None,
            shared: Some(texture),
            source_size: size,
            target_size,
            fit,
        })
    }

    /// Overwrite both planes with a new frame of the same size.
    ///
    /// Returns `false` when the size changed, in which case the caller must
    /// build a new [`YuvWallpaper`].
    pub fn update(&self, queue: &wgpu::Queue, frame: Nv12Planes<'_>) -> bool {
        // Shared (imported) textures are immutable: the caller replaces the
        // whole wallpaper instead of updating in place.
        if self.shared.is_some() {
            return false;
        }
        let (Some(luma_tex), Some(chroma_tex)) = (&self.luma, &self.chroma) else {
            return false;
        };
        let Nv12Planes { size, luma, chroma } = frame;
        if size != self.source_size {
            return false;
        }
        if luma.len() != size.0 as usize * size.1 as usize {
            return false;
        }
        if chroma.len() != luma.len() / 2 {
            return false;
        }
        write_plane(queue, luma_tex, size, luma);
        write_plane(queue, chroma_tex, (size.0 / 2, size.1 / 2), chroma);
        true
    }

    /** Replace the imported shared texture in place, reusing the pipeline,
     *  bind-group layout and sampler. Returns false if not on shared path
     *  or the frame size changed. */
    pub fn update_shared_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: wgpu::Texture,
        size: (u32, u32),
        fit: Fit,
        target_size: (u32, u32),
    ) -> bool {
        if self.shared.is_none() {
            return false;
        }
        if size != self.source_size {
            return false;
        }
        let luma_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("video.shared.luma"),
            aspect: wgpu::TextureAspect::Plane0,
            ..Default::default()
        });
        let chroma_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("video.shared.chroma"),
            aspect: wgpu::TextureAspect::Plane1,
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video.bind_group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&luma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&chroma_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        if fit != self.fit || target_size != self.target_size {
            let values = params_for(fit, size, target_size);
            queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&values));
            self.fit = fit;
            self.target_size = target_size;
        }
        self.shared = Some(texture);
        self.bind_group = bind_group;
        true
    }

    /// Recompute the transform after a resize, keeping the same planes.
    pub fn resize(&self, queue: &wgpu::Queue, target_size: (u32, u32)) {
        let values = params_for(self.fit, self.source_size, target_size);
        queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&values));
    }

    pub fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        mut timer: Option<&mut FrameTimer>,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("video.encoder"),
        });
        let measured = timer
            .as_mut()
            .map(|timer| timer.begin(&mut encoder))
            .unwrap_or(false);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video.pass"),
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

fn plane_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn create_plane(
    device: &wgpu::Device,
    label: &str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn write_plane(queue: &wgpu::Queue, texture: &wgpu::Texture, size: (u32, u32), data: &[u8]) {
    let bytes_per_pixel = if texture.format() == wgpu::TextureFormat::Rg8Unorm {
        2
    } else {
        1
    };
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * bytes_per_pixel),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

/// Pack the shader uniform: fit transform, YUV offsets, and colour matrix.
fn params_for(fit: Fit, source: (u32, u32), target: (u32, u32)) -> [f32; PARAMS_FLOATS] {
    let transform = fit_transform(fit, source, target);
    let matrix = matrix_for(source.1);
    let mut values = [0.0; PARAMS_FLOATS];
    values[..8].copy_from_slice(&transform.to_uniform());
    values[8] = matrix.y_offset;
    values[9] = matrix.y_scale;
    values[10] = matrix.chroma_offset;
    values[11] = matrix.chroma_offset;
    values[12..15].copy_from_slice(&matrix.row_r);
    values[16..19].copy_from_slice(&matrix.row_g);
    values[20..23].copy_from_slice(&matrix.row_b);
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hd_content_uses_bt709() {
        // 1.79 is BT.709's V coefficient; BT.601 uses 1.596 there.
        for height in [721, 1080, 2160] {
            let matrix = matrix_for(height);
            assert!(
                (matrix.row_r[2] - 1.792_741).abs() < 1e-6,
                "height {height} must use BT.709"
            );
        }
    }

    #[test]
    fn sd_content_uses_bt601() {
        let matrix = matrix_for(480);
        assert!((matrix.row_r[2] - 1.596_027).abs() < 1e-6, "BT.601 U→R");
        assert!((matrix.row_b[1] - 2.017_232).abs() < 1e-6, "BT.601 U→B");
    }

    #[test]
    fn params_hold_transform_and_matrix() {
        let values = params_for(Fit::Stretch, (1920, 1080), (1920, 1200));
        assert_eq!(&values[..2], &[1.0, 1.0]);
        assert_eq!(values[8], 16.0 / 255.0);
        assert_eq!(values[10], 128.0 / 255.0);
        assert!((values[14] - 1.792_741).abs() < 1e-6, "row_r v coefficient");
        assert_eq!(values[12], 1.164_384);
    }

    #[test]
    fn params_keep_the_fit_transform() {
        let values = params_for(Fit::Contain, (1080, 1920), (1920, 1200));
        // Letterbox on the sides: ndc_scale.x < 1.
        assert!(values[4] < 1.0);
        assert_eq!(values[5], 1.0);
    }
}
