//! Native Win32 video presentation via D3D11 VideoProcessor + DXGI SwapChain.
//!
//! Used for decoded NV12 video frames so Windows playback does not need a
//! `wgpu::Device` (ADR-0009). Keeps all COM/unsafe code quarantined here (INV-1).

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

use lwe_core::config::Fit;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_COMPARISON_ALWAYS, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_WRITE, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::{Interface, s};

use super::frame_tap::Win32FrameTap;

use crate::{PlatformError, VideoNv12Frame, VideoTextureFrame};

struct D3D11Context {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    factory: IDXGIFactory2,
}

/// HLSL for the crossfade composite (FR-1.6): one fullscreen triangle that
/// mixes the outgoing frame with the incoming one.
const FADE_SHADER: &str = r#"
cbuffer FadeParams : register(b0) {
    float factor;
    float pad0;
    float pad1;
    float pad2;
};
Texture2D old_tex : register(t0);
Texture2D new_tex : register(t1);
SamplerState samp : register(s0);

struct VsOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VsOut vs_main(uint id : SV_VertexID) {
    float2 uv = float2((id << 1) & 2, id & 2);
    VsOut o;
    o.uv = uv;
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    return o;
}

float4 ps_main(VsOut i) : SV_Target {
    float4 a = old_tex.Sample(samp, i.uv);
    float4 b = new_tex.Sample(samp, i.uv);
    return lerp(a, b, factor);
}
"#;

/// One crossfade in progress on a surface.
#[derive(Clone, Copy)]
struct FadeState {
    started: Instant,
    duration: Duration,
}

/// Graphics-pipeline resources that blend `last_frame` and `new_frame`.
struct BlendResources {
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    rasterizer: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    constant: ID3D11Buffer,
    last_srv: ID3D11ShaderResourceView,
    new_srv: ID3D11ShaderResourceView,
}

struct SurfacePresenter {
    swapchain: IDXGISwapChain1,
    output_size: (u32, u32),
    /// VideoProcessor output view into `last_frame`.
    output_view: Option<ID3D11VideoProcessorOutputView>,
    input_size: (u32, u32),
    staging_tex: Option<ID3D11Texture2D>,
    input_tex: Option<ID3D11Texture2D>,
    input_view: Option<ID3D11VideoProcessorInputView>,
    enumerator: Option<ID3D11VideoProcessorEnumerator>,
    processor: Option<ID3D11VideoProcessor>,
    view_texture: Option<ID3D11Texture2D>,
    /// Whether the input view was built for the vendored CPU staging texture.
    /// Texture frames install a decoder view instead, so the CPU path must
    /// not reuse that view when sizes happen to match.
    cpu_input_ready: bool,
    /// Last presented frame at output size (BGRA); the outgoing side of a
    /// crossfade.
    last_frame: Option<ID3D11Texture2D>,
    /// Incoming frame during a crossfade.
    new_frame: Option<ID3D11Texture2D>,
    /// VideoProcessor output view into `new_frame`.
    new_output_view: Option<ID3D11VideoProcessorOutputView>,
    blend: Option<BlendResources>,
    fade: Option<FadeState>,
}

/// Lazily initialized D3D11 video presenter shared across Win32 surfaces.
pub(super) struct Win32VideoPresenter {
    d3d: Option<D3D11Context>,
    surfaces: HashMap<u64, SurfacePresenter>,
}

impl std::fmt::Debug for Win32VideoPresenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32VideoPresenter")
            .field("active", &self.d3d.is_some())
            .field("surfaces", &self.surfaces.len())
            .finish()
    }
}

impl Win32VideoPresenter {
    pub(super) fn new() -> Self {
        Self {
            d3d: None,
            surfaces: HashMap::new(),
        }
    }

    /// Release the swapchain, views, and processor for `surface` (or all
    /// surfaces when `None`). The D3D11 device and its immediate context stay
    /// alive for the life of the daemon: `D3D11CreateDevice` leaks one Thread
    /// handle per call on this Windows/AMD setup (reproduced with a 50-iteration
    /// create/release loop), so recreating the device on every pause/resume or
    /// wallpaper switch leaked one handle per cycle. Keeping one device means
    /// the leak is a single handle per process instead of unbounded growth.
    pub(super) fn release(&mut self, surface: Option<u64>) {
        match surface {
            Some(id) => {
                self.surfaces.remove(&id);
            }
            None => {
                self.surfaces.clear();
            }
        }
    }

    pub(super) fn resize(&mut self, surface_id: u64, size: (u32, u32)) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let Some(surface) = self.surfaces.get_mut(&surface_id) else {
            return;
        };
        if surface.output_size == size {
            return;
        }
        // Drop the output and input views before resizing swapchain buffers.
        surface.output_view = None;
        surface.new_output_view = None;
        surface.input_view = None;
        surface.enumerator = None;
        surface.processor = None;
        surface.view_texture = None;
        surface.cpu_input_ready = false;
        surface.last_frame = None;
        surface.new_frame = None;
        surface.blend = None;
        surface.fade = None;
        // SAFETY: `output_view` was just dropped so no outstanding references to
        // back buffers remain; `size` is non-zero.
        let res = unsafe {
            surface.swapchain.ResizeBuffers(
                2,
                size.0,
                size.1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Default::default(),
            )
        };
        if res.is_ok() {
            surface.output_size = size;
        } else {
            self.surfaces.remove(&surface_id);
        }
    }

    /// Start a crossfade from the frame on `surface_id` to the next frames
    /// presented there (FR-1.6). `duration_ms == 0` disables it.
    pub(super) fn begin_fade(&mut self, surface_id: u64, duration_ms: u32) {
        if duration_ms == 0 {
            return;
        }
        if let Some(surface) = self.surfaces.get_mut(&surface_id) {
            if surface.last_frame.is_some() {
                surface.fade = Some(FadeState {
                    started: Instant::now(),
                    duration: Duration::from_millis(u64::from(duration_ms)),
                });
                tracing::debug!(
                    surface = surface_id,
                    duration_ms,
                    "native video crossfade started"
                );
            }
        }
    }

    pub(super) fn device_ptr(&mut self) -> Option<isize> {
        if self.d3d.is_none() {
            match create_d3d11_context() {
                Ok(ctx) => self.d3d = Some(ctx),
                Err(e) => {
                    tracing::warn!(%e, "failed to create D3D11 context for native video decode");
                    return None;
                }
            }
        }
        self.d3d.as_ref().map(|d3d| d3d.device.as_raw() as isize)
    }

    pub(super) fn present(
        &mut self,
        surface_id: u64,
        hwnd: HWND,
        output_size: (u32, u32),
        frame: VideoNv12Frame<'_>,
        tap: Option<&mut Win32FrameTap>,
    ) -> Result<(), PlatformError> {
        if output_size.0 == 0 || output_size.1 == 0 || frame.width == 0 || frame.height == 0 {
            return Ok(());
        }
        let (w, h, fit) = (frame.width, frame.height, frame.fit);
        self.open_surface(surface_id, hwnd, output_size)?;
        let d3d = self
            .d3d
            .as_ref()
            .ok_or_else(|| PlatformError::Other("D3D11 video context missing".to_owned()))?;
        let surface = self.surfaces.get_mut(&surface_id).ok_or_else(|| {
            PlatformError::Other("D3D11 swapchain missing after resize".to_owned())
        })?;
        surface.input_size = (w, h);
        ensure_input_resources(d3d, surface, (w, h))?;
        ensure_processor_and_input(d3d, surface)?;
        let input_view = surface
            .input_view
            .clone()
            .ok_or_else(|| PlatformError::Other("D3D11 video input view missing".to_owned()))?;
        upload_nv12(d3d, surface, &frame)?;
        present_frame(d3d, surface, &input_view, (w, h), fit, tap)
    }

    pub(super) fn present_texture(
        &mut self,
        surface_id: u64,
        hwnd: HWND,
        output_size: (u32, u32),
        frame: VideoTextureFrame,
        tap: Option<&mut Win32FrameTap>,
    ) -> Result<(), PlatformError> {
        if output_size.0 == 0
            || output_size.1 == 0
            || frame.width == 0
            || frame.height == 0
            || frame.texture_ptr == 0
        {
            return Ok(());
        }
        let (w, h, fit) = (frame.width, frame.height, frame.fit);
        self.open_surface(surface_id, hwnd, output_size)?;
        let d3d = self
            .d3d
            .as_ref()
            .ok_or_else(|| PlatformError::Other("D3D11 video context missing".to_owned()))?;
        let surface = self.surfaces.get_mut(&surface_id).ok_or_else(|| {
            PlatformError::Other("D3D11 swapchain missing after resize".to_owned())
        })?;
        let size_changed = surface.input_size != (w, h);
        surface.input_size = (w, h);
        // Drop the vendored staging textures: this frame comes from the
        // decoder pool on this same device, not from upload_nv12. Keep the
        // enumerator/processor/output view when only the input size changed
        // is handled by ensure_processor_for_texture guards; here we always
        // install a fresh decoder input view below.
        surface.input_view = None;
        surface.input_tex = None;
        surface.staging_tex = None;
        surface.cpu_input_ready = false;
        if size_changed {
            surface.enumerator = None;
            surface.processor = None;
            surface.output_view = None;
        }
        // SAFETY: `frame.texture_ptr` is an AddRef'd ID3D11Texture2D* on this
        // device; borrowed to build an owning clone for the input view.
        let tex_raw = frame.texture_ptr as *mut std::ffi::c_void;
        let tex = unsafe { <ID3D11Texture2D as Interface>::from_raw_borrowed(&tex_raw) }
            .ok_or_else(|| PlatformError::Other("null decoder texture".to_owned()))?;
        surface.view_texture = Some(tex.clone());
        ensure_processor_for_texture(d3d, surface, frame.array_slice)?;
        let input_view = surface
            .input_view
            .clone()
            .ok_or_else(|| PlatformError::Other("D3D11 video input view missing".to_owned()))?;
        // The blit is queued on the video context; once it returns, this
        // thread owns no further use of the decoder texture. Drop our input
        // view and clone now instead of holding them until the next frame:
        // holding them kept a view on a pool texture the decode worker may
        // already have returned to FFmpeg (see HELD_TEXTURE_FRAMES in
        // lwe-media). The swapchain already copied the result at Present.
        let result = present_frame(d3d, surface, &input_view, (w, h), fit, tap);
        surface.input_view = None;
        surface.view_texture = None;
        result
    }

    fn open_surface(
        &mut self,
        surface_id: u64,
        hwnd: HWND,
        output_size: (u32, u32),
    ) -> Result<(), PlatformError> {
        if self.d3d.is_none() {
            self.d3d = Some(create_d3d11_context()?);
        }
        let d3d = self.d3d.as_ref().ok_or_else(|| {
            PlatformError::Other("D3D11 video context missing after initialization".to_owned())
        })?;
        if let std::collections::hash_map::Entry::Vacant(slot) = self.surfaces.entry(surface_id) {
            let swapchain = create_swapchain(&d3d.factory, &d3d.device, hwnd, output_size)?;
            slot.insert(SurfacePresenter {
                swapchain,
                output_size,
                output_view: None,
                input_size: (0, 0),
                staging_tex: None,
                input_tex: None,
                input_view: None,
                enumerator: None,
                processor: None,
                view_texture: None,
                cpu_input_ready: false,
                last_frame: None,
                new_frame: None,
                new_output_view: None,
                blend: None,
                fade: None,
            });
        } else {
            self.resize(surface_id, output_size);
        }
        Ok(())
    }
}

fn create_d3d11_context() -> Result<D3D11Context, PlatformError> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut chosen = D3D_FEATURE_LEVEL::default();

    // SAFETY: all out-pointers are valid locals and `feature_levels` is a live slice.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut chosen),
            Some(&mut context),
        )
    }
    .map_err(|e| PlatformError::Other(format!("creating D3D11 device for video: {e}")))?;

    let device = device
        .ok_or_else(|| PlatformError::Other("D3D11CreateDevice returned no device".to_owned()))?;
    let context = context
        .ok_or_else(|| PlatformError::Other("D3D11CreateDevice returned no context".to_owned()))?;

    // The decode worker (FFmpeg D3D11VA) and the render thread share this
    // device and its immediate context. D3D11 contexts are not free-threaded:
    // concurrent calls (decoder submit vs. video-processor blit) race inside
    // the driver and crashed amdxx64.dll. Turn on the runtime's own
    // serialization, which covers every D3D11 immediate/video context call
    // from any thread on this device.
    if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
        // SAFETY: `multithread` is a live interface on `context`; the call
        // only enables the runtime lock. `SetMultithreadProtected` returns
        // the previous state.
        let previous = unsafe { multithread.SetMultithreadProtected(true) };
        if !previous.as_bool() {
            tracing::info!("enabled D3D11 multithread protection for shared video device");
        }
    } else {
        tracing::warn!("D3D11 multithread interface unavailable; shared device calls are unsafe");
    }

    let video_device: ID3D11VideoDevice = device
        .cast()
        .map_err(|e| PlatformError::Other(format!("querying ID3D11VideoDevice: {e}")))?;
    let video_context: ID3D11VideoContext = context
        .cast()
        .map_err(|e| PlatformError::Other(format!("querying ID3D11VideoContext: {e}")))?;

    let dxgi_device: IDXGIDevice = device
        .cast()
        .map_err(|e| PlatformError::Other(format!("querying IDXGIDevice: {e}")))?;
    // SAFETY: `dxgi_device` is a live COM interface; `GetAdapter` and `GetParent`
    // return owned COM interfaces.
    let factory: IDXGIFactory2 = unsafe {
        let adapter: IDXGIAdapter = dxgi_device
            .GetAdapter()
            .map_err(|e| PlatformError::Other(format!("querying IDXGIAdapter: {e}")))?;
        adapter
            .GetParent()
            .map_err(|e| PlatformError::Other(format!("querying IDXGIFactory2: {e}")))?
    };

    tracing::info!("D3D11 video presenter initialized");
    Ok(D3D11Context {
        device,
        context,
        video_device,
        video_context,
        factory,
    })
}

fn create_swapchain(
    factory: &IDXGIFactory2,
    device: &ID3D11Device,
    hwnd: HWND,
    size: (u32, u32),
) -> Result<IDXGISwapChain1, PlatformError> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: size.0,
        Height: size.1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    };
    // SAFETY: `device`, `hwnd`, and `desc` are valid for the duration of the call.
    unsafe { factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }
        .map_err(|e| PlatformError::Other(format!("creating DXGI swapchain for video: {e}")))
}

fn ensure_input_resources(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
    input_size: (u32, u32),
) -> Result<(), PlatformError> {
    if surface.cpu_input_ready && surface.input_size == input_size && surface.input_view.is_some() {
        return Ok(());
    }
    surface.input_view = None;
    surface.input_tex = None;
    surface.staging_tex = None;
    surface.view_texture = None;
    surface.enumerator = None;
    surface.processor = None;
    surface.cpu_input_ready = false;

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: input_size.0,
        Height: input_size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let mut staging_tex = None;
    // SAFETY: `staging_desc` and out-pointer are valid locals.
    unsafe {
        d3d.device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging_tex))
    }
    .map_err(|e| PlatformError::Other(format!("creating NV12 staging texture: {e}")))?;

    let input_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_DEFAULT,
        CPUAccessFlags: 0,
        ..staging_desc
    };
    let mut input_tex = None;
    // SAFETY: `input_desc` and out-pointer are valid locals.
    unsafe {
        d3d.device
            .CreateTexture2D(&input_desc, None, Some(&mut input_tex))
    }
    .map_err(|e| PlatformError::Other(format!("creating NV12 GPU texture: {e}")))?;
    let input_tex = input_tex.ok_or_else(|| {
        PlatformError::Other("CreateTexture2D returned no NV12 texture".to_owned())
    })?;

    surface.staging_tex = staging_tex;
    surface.input_tex = Some(input_tex);
    surface.input_size = input_size;
    surface.cpu_input_ready = true;
    Ok(())
}

/// Create the video processor and the CPU-path input view when absent.
///
/// Output views are created per target texture by [`ensure_output_views`].
fn ensure_processor_and_input(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
) -> Result<(), PlatformError> {
    if surface.enumerator.is_none() || surface.processor.is_none() {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: surface.input_size.0,
            InputHeight: surface.input_size.1,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: surface.output_size.0,
            OutputHeight: surface.output_size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: `content_desc` is a valid stack struct.
        let enumerator = unsafe {
            d3d.video_device
                .CreateVideoProcessorEnumerator(&content_desc)
        }
        .map_err(|e| {
            PlatformError::Other(format!("creating D3D11 video processor enumerator: {e}"))
        })?;
        // SAFETY: `enumerator` is valid and rate conversion index 0 always exists.
        let processor = unsafe { d3d.video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| PlatformError::Other(format!("creating D3D11 video processor: {e}")))?;

        let input_tex = surface
            .input_tex
            .as_ref()
            .ok_or_else(|| PlatformError::Other("NV12 input texture missing".to_owned()))?;
        let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: Default::default(),
            },
        };
        let mut input_view = None;
        // SAFETY: `input_tex`, `enumerator`, and `view_desc` are valid live objects.
        unsafe {
            d3d.video_device.CreateVideoProcessorInputView(
                input_tex,
                &enumerator,
                &view_desc,
                Some(&mut input_view),
            )
        }
        .map_err(|e| PlatformError::Other(format!("creating D3D11 video input view: {e}")))?;

        surface.enumerator = Some(enumerator);
        surface.processor = Some(processor);
        surface.input_view = input_view;
    }
    let _ = D3D11_BIND_RENDER_TARGET;
    Ok(())
}

fn create_output_view(
    d3d: &D3D11Context,
    enumerator: &ID3D11VideoProcessorEnumerator,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorOutputView, PlatformError> {
    let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    let mut output_view = None;
    // SAFETY: `texture`, `enumerator`, and `out_desc` are valid live objects.
    unsafe {
        d3d.video_device.CreateVideoProcessorOutputView(
            texture,
            enumerator,
            &out_desc,
            Some(&mut output_view),
        )
    }
    .map_err(|e| PlatformError::Other(format!("creating D3D11 video output view: {e}")))?;
    output_view.ok_or_else(|| PlatformError::Other("no D3D11 video output view".to_owned()))
}

/// Create the BGRA frame textures and their VideoProcessor output views when
/// missing. `last_frame` always exists; `new_frame` only during a crossfade.
fn ensure_output_views(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
    need_new: bool,
) -> Result<(), PlatformError> {
    if surface.last_frame.is_none() {
        let texture = create_bgra_texture(&d3d.device, surface.output_size)?;
        let view = {
            let enumerator = surface
                .enumerator
                .as_ref()
                .ok_or_else(|| PlatformError::Other("D3D11 video enumerator missing".to_owned()))?;
            create_output_view(d3d, enumerator, &texture)?
        };
        surface.last_frame = Some(texture);
        surface.output_view = Some(view);
    }
    if need_new && surface.new_frame.is_none() {
        let texture = create_bgra_texture(&d3d.device, surface.output_size)?;
        let view = {
            let enumerator = surface
                .enumerator
                .as_ref()
                .ok_or_else(|| PlatformError::Other("D3D11 video enumerator missing".to_owned()))?;
            create_output_view(d3d, enumerator, &texture)?
        };
        surface.new_frame = Some(texture);
        surface.new_output_view = Some(view);
    }
    Ok(())
}

fn create_bgra_texture(
    device: &ID3D11Device,
    size: (u32, u32),
) -> Result<ID3D11Texture2D, PlatformError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` and the out-pointer are valid locals.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| PlatformError::Other(format!("creating BGRA frame texture: {e}")))?;
    texture
        .ok_or_else(|| PlatformError::Other("CreateTexture2D returned no BGRA texture".to_owned()))
}

fn ensure_processor_for_texture(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
    array_slice: u32,
) -> Result<(), PlatformError> {
    if surface.enumerator.is_none() || surface.processor.is_none() {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: surface.input_size.0,
            InputHeight: surface.input_size.1,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: surface.output_size.0,
            OutputHeight: surface.output_size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: `content_desc` is a valid stack struct.
        let enumerator = unsafe {
            d3d.video_device
                .CreateVideoProcessorEnumerator(&content_desc)
        }
        .map_err(|e| {
            PlatformError::Other(format!("creating D3D11 video processor enumerator: {e}"))
        })?;
        // SAFETY: `enumerator` is valid and rate conversion index 0 always exists.
        let processor = unsafe { d3d.video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| PlatformError::Other(format!("creating D3D11 video processor: {e}")))?;
        surface.enumerator = Some(enumerator);
        surface.processor = Some(processor);
    }
    // The input view is recreated per frame: the decoder texture and its
    // array slice change every frame.
    let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: array_slice,
            },
        },
    };
    let texture = surface
        .view_texture
        .as_ref()
        .ok_or_else(|| PlatformError::Other("D3D11 decoder texture missing".to_owned()))?;
    let enumerator = surface
        .enumerator
        .as_ref()
        .ok_or_else(|| PlatformError::Other("D3D11 video enumerator missing".to_owned()))?;
    let mut input_view = None;
    // SAFETY: `texture` and `enumerator` are live objects above.
    unsafe {
        d3d.video_device.CreateVideoProcessorInputView(
            texture,
            enumerator,
            &view_desc,
            Some(&mut input_view),
        )
    }
    .map_err(|e| PlatformError::Other(format!("creating D3D11 video input view: {e}")))?;
    surface.input_view = input_view;
    Ok(())
}

fn upload_nv12(
    d3d: &D3D11Context,
    surface: &SurfacePresenter,
    frame: &VideoNv12Frame<'_>,
) -> Result<(), PlatformError> {
    let staging = surface
        .staging_tex
        .as_ref()
        .ok_or_else(|| PlatformError::Other("NV12 staging texture missing".to_owned()))?;
    let input = surface
        .input_tex
        .as_ref()
        .ok_or_else(|| PlatformError::Other("NV12 input texture missing".to_owned()))?;

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `staging` is `D3D11_USAGE_STAGING | D3D11_CPU_ACCESS_WRITE` and
    // `mapped` is valid for the `Map`..`Unmap` span.
    unsafe {
        d3d.context
            .Map(staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))
    }
    .map_err(|e| PlatformError::Other(format!("mapping NV12 staging texture: {e}")))?;

    let dst_pitch = mapped.RowPitch as usize;
    let width = frame.width as usize;
    let height = frame.height as usize;
    let chroma_h = height / 2;

    // SAFETY: `mapped.pData` points to `dst_pitch * (height + chroma_h)` bytes
    // allocated by D3D11 for the NV12 staging texture.
    unsafe {
        let dst_base = mapped.pData.cast::<u8>();
        for row in 0..height {
            let src_off = row * frame.y_stride as usize;
            let dst_off = row * dst_pitch;
            if src_off + width <= frame.y.len() {
                std::ptr::copy_nonoverlapping(
                    frame.y.as_ptr().add(src_off),
                    dst_base.add(dst_off),
                    width,
                );
            }
        }
        let uv_base = dst_base.add(height * dst_pitch);
        for row in 0..chroma_h {
            let src_off = row * frame.uv_stride as usize;
            let dst_off = row * dst_pitch;
            if src_off + width <= frame.uv.len() {
                std::ptr::copy_nonoverlapping(
                    frame.uv.as_ptr().add(src_off),
                    uv_base.add(dst_off),
                    width,
                );
            }
        }
        d3d.context.Unmap(staging, 0);
        d3d.context.CopyResource(input, staging);
    }
    Ok(())
}

fn blit(
    d3d: &D3D11Context,
    surface: &SurfacePresenter,
    output_view: &ID3D11VideoProcessorOutputView,
    input_view: &ID3D11VideoProcessorInputView,
    frame_size: (u32, u32),
    fit: Fit,
) -> Result<(), PlatformError> {
    let processor = surface
        .processor
        .as_ref()
        .ok_or_else(|| PlatformError::Other("D3D11 video processor missing".to_owned()))?;

    let (src_rect, dst_rect) = fit_rects(frame_size, surface.output_size, fit);
    let target_rect = RECT {
        left: 0,
        top: 0,
        right: surface.output_size.0 as i32,
        bottom: surface.output_size.1 as i32,
    };
    let bg = D3D11_VIDEO_COLOR {
        Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR_0 {
            RGBA: D3D11_VIDEO_COLOR_RGBA {
                R: 0.0,
                G: 0.0,
                B: 0.0,
                A: 1.0,
            },
        },
    };
    let color_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
        _bitfield: if frame_size.1 >= 720 { 1 << 2 } else { 0 },
    };
    let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
        Enable: true.into(),
        pInputSurface: std::mem::ManuallyDrop::new(Some(input_view.clone())),
        ..Default::default()
    }];

    // SAFETY: `processor`, `output_view`, `input_view`, and stack structs are valid.
    unsafe {
        d3d.video_context
            .VideoProcessorSetOutputTargetRect(processor, true, Some(&target_rect));
        d3d.video_context
            .VideoProcessorSetOutputBackgroundColor(processor, false, &bg);
        d3d.video_context
            .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));
        d3d.video_context
            .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
        d3d.video_context
            .VideoProcessorSetStreamColorSpace(processor, 0, &color_space);
        // SAFETY: `streams[0].pInputSurface` is a `ManuallyDrop` handle that
        // borrows `input_view`; nothing else owns it during the blit.
        let blt = d3d
            .video_context
            .VideoProcessorBlt(processor, output_view, 0, &streams);
        blt.map_err(|e| PlatformError::Other(format!("D3D11 VideoProcessorBlt failed: {e}")))?;
        // Drop the `ManuallyDrop` handle we cloned into `streams[0]`.
        drop(std::mem::ManuallyDrop::into_inner(
            std::mem::ManuallyDrop::new(streams[0].pInputSurface.take().unwrap()),
        ));
    }
    Ok(())
}

/// Show one decoded frame: blit it into the frame texture, composite it over
/// the outgoing frame while a crossfade is active (FR-1.6), then present.
fn present_frame(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
    input_view: &ID3D11VideoProcessorInputView,
    frame_size: (u32, u32),
    fit: Fit,
    mut tap: Option<&mut Win32FrameTap>,
) -> Result<(), PlatformError> {
    let need_new = surface.fade.is_some();
    ensure_output_views(d3d, surface, need_new)?;

    if let Some(fade) = surface.fade {
        if fade.started.elapsed() >= fade.duration {
            // Fade finished: keep the newest frame as the new reference.
            if let Some(new_tex) = surface.new_frame.take() {
                surface.last_frame = Some(new_tex);
            }
            if let Some(new_view) = surface.new_output_view.take() {
                surface.output_view = Some(new_view);
            }
            surface.blend = None;
            surface.fade = None;
            tracing::debug!("native video crossfade finished");
        }
    }

    if let Some(fade) = surface.fade {
        let elapsed = fade.started.elapsed().as_secs_f32();
        let factor = (elapsed / fade.duration.as_secs_f32()).clamp(0.0, 1.0);
        let blended = (|| -> Result<(), PlatformError> {
            ensure_blend(d3d, surface)?;
            let new_output_view = surface.new_output_view.clone().ok_or_else(|| {
                PlatformError::Other("D3D11 video output view missing".to_owned())
            })?;
            blit(d3d, surface, &new_output_view, input_view, frame_size, fit)?;
            blend_to_backbuffer(d3d, surface, factor)
        })();
        match blended {
            Ok(()) => {
                capture_tap(tap.as_deref_mut(), d3d, surface);
                return present_swapchain(surface);
            }
            Err(error) => {
                // A crossfade is cosmetic: fall back to a hard cut, never fail
                // the video frame because of it.
                tracing::warn!(%error, "crossfade composite failed; using a hard cut");
                surface.fade = None;
                surface.blend = None;
            }
        }
    }

    let output_view = surface
        .output_view
        .clone()
        .ok_or_else(|| PlatformError::Other("D3D11 video output view missing".to_owned()))?;
    blit(d3d, surface, &output_view, input_view, frame_size, fit)?;
    // SAFETY: swapchain buffer 0 is the current back buffer.
    let back_buffer: ID3D11Texture2D = unsafe { surface.swapchain.GetBuffer(0) }
        .map_err(|e| PlatformError::Other(format!("getting DXGI back buffer: {e}")))?;
    let last_frame = surface
        .last_frame
        .as_ref()
        .ok_or_else(|| PlatformError::Other("BGRA frame texture missing".to_owned()))?;
    // SAFETY: `back_buffer` and `last_frame` have the same size and BGRA8
    // format; CopyResource copies the whole surface and neither texture has an
    // outstanding reference at this point.
    unsafe { d3d.context.CopyResource(&back_buffer, last_frame) };
    capture_tap(tap, d3d, surface);
    present_swapchain(surface)
}

/// Mirror the presented back buffer into the cross-process frame tap, when one
/// is attached. A failure only hides the live backdrop; it never fails a video
/// frame.
fn capture_tap(tap: Option<&mut Win32FrameTap>, d3d: &D3D11Context, surface: &SurfacePresenter) {
    let Some(tap) = tap else {
        return;
    };
    // SAFETY: swapchain buffer 0 is the current back buffer.
    let back_buffer: ID3D11Texture2D = match unsafe { surface.swapchain.GetBuffer(0) } {
        Ok(back_buffer) => back_buffer,
        Err(error) => {
            tracing::debug!(%error, "frame tap could not read the video back buffer");
            return;
        }
    };
    tap.capture_from_device(&d3d.device, &d3d.context, &back_buffer);
}

fn present_swapchain(surface: &SurfacePresenter) -> Result<(), PlatformError> {
    // Presentation interval 1 waits for vsync; a wallpaper does not need the
    // extra latency of interval 0 tearing rules, and vsync keeps the blit
    // offscreen cost honest. A device-lost error here must fail the frame so
    // the daemon falls back or recreates the surface.
    // SAFETY: `surface.swapchain` is a valid DXGI swapchain; an interval of
    // 1 with no flags is a well-formed present request.
    let present_hr = unsafe {
        surface
            .swapchain
            .Present(1, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0))
    };
    present_hr
        .ok()
        .map_err(|e| PlatformError::Other(format!("DXGI Present failed: {e}")))?;
    Ok(())
}

/// Create the blend pipeline objects for the current `last_frame` and
/// `new_frame` textures.
fn ensure_blend(d3d: &D3D11Context, surface: &mut SurfacePresenter) -> Result<(), PlatformError> {
    if surface.blend.is_some() {
        return Ok(());
    }
    let last = surface
        .last_frame
        .as_ref()
        .ok_or_else(|| PlatformError::Other("BGRA last frame missing".to_owned()))?;
    let new = surface
        .new_frame
        .as_ref()
        .ok_or_else(|| PlatformError::Other("BGRA new frame missing".to_owned()))?;

    let vs_blob = compile_shader(FADE_SHADER, s!("vs_main"), s!("vs_5_0"))?;
    let ps_blob = compile_shader(FADE_SHADER, s!("ps_main"), s!("ps_5_0"))?;
    // SAFETY: both blobs are live and their buffers stay valid until dropped.
    let vs_bytes = unsafe {
        std::slice::from_raw_parts(
            vs_blob.GetBufferPointer().cast::<u8>(),
            vs_blob.GetBufferSize(),
        )
    };
    // SAFETY: same as above for the pixel shader blob.
    let ps_bytes = unsafe {
        std::slice::from_raw_parts(
            ps_blob.GetBufferPointer().cast::<u8>(),
            ps_blob.GetBufferSize(),
        )
    };
    let mut vertex_shader = None;
    // SAFETY: the bytecode slice is live for the call.
    unsafe {
        d3d.device
            .CreateVertexShader(vs_bytes, None, Some(&mut vertex_shader))
    }
    .map_err(|e| PlatformError::Other(format!("creating crossfade vertex shader: {e}")))?;
    let vertex_shader = vertex_shader
        .ok_or_else(|| PlatformError::Other("no crossfade vertex shader".to_owned()))?;
    let mut pixel_shader = None;
    // SAFETY: the bytecode slice is live for the call.
    unsafe {
        d3d.device
            .CreatePixelShader(ps_bytes, None, Some(&mut pixel_shader))
    }
    .map_err(|e| PlatformError::Other(format!("creating crossfade pixel shader: {e}")))?;
    let pixel_shader =
        pixel_shader.ok_or_else(|| PlatformError::Other("no crossfade pixel shader".to_owned()))?;

    let buffer_desc = D3D11_BUFFER_DESC {
        ByteWidth: 16,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut constant = None;
    // SAFETY: `buffer_desc` and the out-pointer are valid locals.
    unsafe {
        d3d.device
            .CreateBuffer(&buffer_desc, None, Some(&mut constant))
    }
    .map_err(|e| PlatformError::Other(format!("creating crossfade constant buffer: {e}")))?;
    let constant =
        constant.ok_or_else(|| PlatformError::Other("no crossfade constant buffer".to_owned()))?;

    let sampler_desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        ComparisonFunc: D3D11_COMPARISON_ALWAYS,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut sampler = None;
    // SAFETY: `sampler_desc` and the out-pointer are valid locals.
    unsafe {
        d3d.device
            .CreateSamplerState(&sampler_desc, Some(&mut sampler))
    }
    .map_err(|e| PlatformError::Other(format!("creating crossfade sampler: {e}")))?;
    let sampler = sampler.ok_or_else(|| PlatformError::Other("no crossfade sampler".to_owned()))?;

    let rasterizer_desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        ..Default::default()
    };
    let mut rasterizer = None;
    // SAFETY: `rasterizer_desc` and the out-pointer are valid locals.
    unsafe {
        d3d.device
            .CreateRasterizerState(&rasterizer_desc, Some(&mut rasterizer))
    }
    .map_err(|e| PlatformError::Other(format!("creating crossfade rasterizer state: {e}")))?;
    let rasterizer = rasterizer
        .ok_or_else(|| PlatformError::Other("no crossfade rasterizer state".to_owned()))?;

    let mut last_srv = None;
    // SAFETY: `last` is a live texture created with BIND_SHADER_RESOURCE.
    unsafe {
        d3d.device
            .CreateShaderResourceView(last, None, Some(&mut last_srv))
    }
    .map_err(|e| PlatformError::Other(format!("creating old frame view: {e}")))?;
    let last_srv = last_srv.ok_or_else(|| PlatformError::Other("no old frame view".to_owned()))?;
    let mut new_srv = None;
    // SAFETY: `new` is a live texture created with BIND_SHADER_RESOURCE.
    unsafe {
        d3d.device
            .CreateShaderResourceView(new, None, Some(&mut new_srv))
    }
    .map_err(|e| PlatformError::Other(format!("creating new frame view: {e}")))?;
    let new_srv = new_srv.ok_or_else(|| PlatformError::Other("no new frame view".to_owned()))?;

    surface.blend = Some(BlendResources {
        vertex_shader,
        pixel_shader,
        rasterizer,
        sampler,
        constant,
        last_srv,
        new_srv,
    });
    Ok(())
}

fn compile_shader(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> Result<windows::Win32::Graphics::Direct3D::ID3DBlob, PlatformError> {
    let mut blob = None;
    let mut errors = None;
    // SAFETY: `source` is a live slice; `entry` and `target` are NUL-terminated
    // statics from `s!`; both out-pointers are valid locals.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let detail = errors
            .as_ref()
            .map(|blob| {
                // SAFETY: the blob is live and its buffer holds compiler text.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                String::from_utf8_lossy(bytes).trim().to_owned()
            })
            .unwrap_or_default();
        return Err(PlatformError::Other(format!(
            "compiling crossfade shader: {error} {detail}"
        )));
    }
    blob.ok_or_else(|| PlatformError::Other("D3DCompile returned no shader".to_owned()))
}

/// Mix `last_frame` and `new_frame` into the current back buffer.
fn blend_to_backbuffer(
    d3d: &D3D11Context,
    surface: &SurfacePresenter,
    factor: f32,
) -> Result<(), PlatformError> {
    let blend = surface
        .blend
        .as_ref()
        .ok_or_else(|| PlatformError::Other("crossfade resources missing".to_owned()))?;
    // SAFETY: swapchain buffer 0 is the current back buffer.
    let back_buffer: ID3D11Texture2D = unsafe { surface.swapchain.GetBuffer(0) }
        .map_err(|e| PlatformError::Other(format!("getting DXGI back buffer: {e}")))?;
    let mut view = None;
    // SAFETY: `back_buffer` is alive for the call and the RTV uses the default view.
    unsafe {
        d3d.device
            .CreateRenderTargetView(&back_buffer, None, Some(&mut view))
    }
    .map_err(|e| PlatformError::Other(format!("creating back buffer view: {e}")))?;
    let view = view.ok_or_else(|| PlatformError::Other("no back buffer view".to_owned()))?;

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `constant` is DYNAMIC with CPU write access; `mapped` is valid
    // until the matching Unmap below.
    unsafe {
        d3d.context.Map(
            &blend.constant,
            0,
            D3D11_MAP_WRITE_DISCARD,
            0,
            Some(&mut mapped),
        )
    }
    .map_err(|e| PlatformError::Other(format!("mapping crossfade constants: {e}")))?;
    // SAFETY: `mapped.pData` points to the 16-byte constant buffer, which is
    // written once before Unmap.
    unsafe {
        let values: [f32; 4] = [factor.clamp(0.0, 1.0), 0.0, 0.0, 0.0];
        std::ptr::copy_nonoverlapping(values.as_ptr().cast::<u8>(), mapped.pData.cast::<u8>(), 16);
        d3d.context.Unmap(&blend.constant, 0);
    }

    let viewport = D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: surface.output_size.0 as f32,
        Height: surface.output_size.1 as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    };
    // SAFETY: all bound objects are live COM interfaces owned by `blend`,
    // `surface`, or `view`; Draw writes only to the bound back buffer.
    unsafe {
        d3d.context.RSSetViewports(Some(&[viewport]));
        d3d.context.RSSetState(&blend.rasterizer);
        d3d.context.OMSetRenderTargets(Some(&[Some(view)]), None);
        d3d.context
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        d3d.context.VSSetShader(&blend.vertex_shader, None);
        d3d.context.PSSetShader(&blend.pixel_shader, None);
        d3d.context
            .PSSetSamplers(0, Some(&[Some(blend.sampler.clone())]));
        d3d.context
            .PSSetConstantBuffers(0, Some(&[Some(blend.constant.clone())]));
        d3d.context.PSSetShaderResources(
            0,
            Some(&[Some(blend.last_srv.clone()), Some(blend.new_srv.clone())]),
        );
        d3d.context.Draw(3, 0);
        // Unbind the views so the next video-processor blit can write them.
        d3d.context.PSSetShaderResources(0, Some(&[None, None]));
        d3d.context.OMSetRenderTargets(None, None);
    }
    Ok(())
}

/// Compute `(source_rect, dest_rect)` for `D3D11VideoProcessor` from `Fit`.
pub(super) fn fit_rects(src: (u32, u32), dst: (u32, u32), fit: Fit) -> (RECT, RECT) {
    let (sw, sh) = (src.0 as f64, src.1 as f64);
    let (dw, dh) = (dst.0 as f64, dst.1 as f64);
    let full_src = RECT {
        left: 0,
        top: 0,
        right: src.0 as i32,
        bottom: src.1 as i32,
    };
    let full_dst = RECT {
        left: 0,
        top: 0,
        right: dst.0 as i32,
        bottom: dst.1 as i32,
    };
    if sw <= 0.0 || sh <= 0.0 || dw <= 0.0 || dh <= 0.0 {
        return (full_src, full_dst);
    }
    match fit {
        Fit::Stretch => (full_src, full_dst),
        Fit::Contain => {
            let scale = (dw / sw).min(dh / sh);
            let rw = (sw * scale).round() as i32;
            let rh = (sh * scale).round() as i32;
            let x = ((dst.0 as i32 - rw) / 2).max(0);
            let y = ((dst.1 as i32 - rh) / 2).max(0);
            (
                full_src,
                RECT {
                    left: x,
                    top: y,
                    right: x + rw,
                    bottom: y + rh,
                },
            )
        }
        Fit::Cover => {
            let scale = (dw / sw).max(dh / sh);
            let cw = (dw / scale).round() as i32;
            let ch = (dh / scale).round() as i32;
            let x = ((src.0 as i32 - cw) / 2).max(0);
            let y = ((src.1 as i32 - ch) / 2).max(0);
            (
                RECT {
                    left: x,
                    top: y,
                    right: (x + cw).min(src.0 as i32),
                    bottom: (y + ch).min(src.1 as i32),
                },
                full_dst,
            )
        }
        Fit::Center => {
            let rw = src.0.min(dst.0) as i32;
            let rh = src.1.min(dst.1) as i32;
            let sx = ((src.0 as i32 - rw) / 2).max(0);
            let sy = ((src.1 as i32 - rh) / 2).max(0);
            let dx = ((dst.0 as i32 - rw) / 2).max(0);
            let dy = ((dst.1 as i32 - rh) / 2).max(0);
            (
                RECT {
                    left: sx,
                    top: sy,
                    right: sx + rw,
                    bottom: sy + rh,
                },
                RECT {
                    left: dx,
                    top: dy,
                    right: dx + rw,
                    bottom: dy + rh,
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_letterboxes_tall_or_wide_sources() {
        let (s, d) = fit_rects((1920, 1080), (1920, 1200), Fit::Contain);
        assert_eq!((s.right, s.bottom), (1920, 1080));
        assert_eq!((d.left, d.top, d.right, d.bottom), (0, 60, 1920, 1140));
    }

    #[test]
    fn cover_crops_the_wider_axis() {
        let (s, d) = fit_rects((1920, 1080), (1080, 1080), Fit::Cover);
        assert_eq!((s.left, s.top, s.right, s.bottom), (420, 0, 1500, 1080));
        assert_eq!((d.right, d.bottom), (1080, 1080));
    }
}
