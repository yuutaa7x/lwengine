//! Native Win32 video presentation via D3D11 VideoProcessor + DXGI SwapChain.
//!
//! Used for decoded NV12 video frames so Windows playback does not need a
//! `wgpu::Device` (ADR-0009). Keeps all COM/unsafe code quarantined here (INV-1).

#![allow(unsafe_code)]

use std::collections::HashMap;

use lwe_core::config::Fit;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::Interface;

use crate::{PlatformError, VideoNv12Frame, VideoTextureFrame};

struct D3D11Context {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    factory: IDXGIFactory2,
}

struct SurfacePresenter {
    swapchain: IDXGISwapChain1,
    output_size: (u32, u32),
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
        surface.input_view = None;
        surface.enumerator = None;
        surface.processor = None;
        surface.view_texture = None;
        surface.cpu_input_ready = false;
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
        ensure_processor_and_output(d3d, surface)?;
        let input_view = surface
            .input_view
            .clone()
            .ok_or_else(|| PlatformError::Other("D3D11 video input view missing".to_owned()))?;
        upload_nv12(d3d, surface, &frame)?;
        blt_and_present(d3d, surface, &input_view, (w, h), fit)
    }

    pub(super) fn present_texture(
        &mut self,
        surface_id: u64,
        hwnd: HWND,
        output_size: (u32, u32),
        frame: VideoTextureFrame,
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
        let result = blt_and_present(d3d, surface, &input_view, (w, h), fit);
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

fn ensure_processor_and_output(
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

    if surface.output_view.is_none() {
        let enumerator = surface
            .enumerator
            .as_ref()
            .ok_or_else(|| PlatformError::Other("D3D11 video enumerator missing".to_owned()))?;
        // SAFETY: swapchain buffer 0 is a valid `ID3D11Texture2D`.
        let back_buffer: ID3D11Texture2D = unsafe { surface.swapchain.GetBuffer(0) }
            .map_err(|e| PlatformError::Other(format!("getting DXGI back buffer: {e}")))?;
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut output_view = None;
        // SAFETY: `back_buffer`, `enumerator`, and `out_desc` are valid live objects.
        unsafe {
            d3d.video_device.CreateVideoProcessorOutputView(
                &back_buffer,
                enumerator,
                &out_desc,
                Some(&mut output_view),
            )
        }
        .map_err(|e| PlatformError::Other(format!("creating D3D11 video output view: {e}")))?;
        surface.output_view = output_view;
    }

    let _ = D3D11_BIND_RENDER_TARGET;
    Ok(())
}

fn ensure_output_view(
    d3d: &D3D11Context,
    surface: &mut SurfacePresenter,
) -> Result<(), PlatformError> {
    if surface.output_view.is_none() {
        let enumerator = surface
            .enumerator
            .as_ref()
            .ok_or_else(|| PlatformError::Other("D3D11 video enumerator missing".to_owned()))?;
        // SAFETY: swapchain buffer 0 is a valid `ID3D11Texture2D`.
        let back_buffer: ID3D11Texture2D = unsafe { surface.swapchain.GetBuffer(0) }
            .map_err(|e| PlatformError::Other(format!("getting DXGI back buffer: {e}")))?;
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut output_view = None;
        // SAFETY: `back_buffer`, `enumerator`, and `out_desc` are valid live objects.
        unsafe {
            d3d.video_device.CreateVideoProcessorOutputView(
                &back_buffer,
                enumerator,
                &out_desc,
                Some(&mut output_view),
            )
        }
        .map_err(|e| PlatformError::Other(format!("creating D3D11 video output view: {e}")))?;
        surface.output_view = output_view;
    }
    Ok(())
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
    ensure_output_view(d3d, surface)?;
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

fn blt_and_present(
    d3d: &D3D11Context,
    surface: &SurfacePresenter,
    input_view: &ID3D11VideoProcessorInputView,
    frame_size: (u32, u32),
    fit: Fit,
) -> Result<(), PlatformError> {
    let processor = surface
        .processor
        .as_ref()
        .ok_or_else(|| PlatformError::Other("D3D11 video processor missing".to_owned()))?;
    let output_view = surface
        .output_view
        .as_ref()
        .ok_or_else(|| PlatformError::Other("D3D11 video output view missing".to_owned()))?;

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
