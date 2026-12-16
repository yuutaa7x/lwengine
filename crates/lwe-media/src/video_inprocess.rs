
use std::path::Path;

use ffmpeg_next as ffmpeg;

#[cfg(windows)]
use windows::Win32::Foundation::HANDLE;
#[cfg(windows)]
/// Best hardware decoder for this platform, in preference order.
fn hw_candidates() -> &'static [&'static str] {
    if cfg!(windows) {
        &["d3d12va", "d3d11va", "dxva2"]
    } else {
        &["vaapi"]
    }
}

fn hw_type(name: &str) -> Option<ffmpeg::ffi::AVHWDeviceType> {
    match name {
        "d3d12va" => Some(ffmpeg::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D12VA),
        "d3d11va" => Some(ffmpeg::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA),
        "dxva2" => Some(ffmpeg::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_DXVA2),
        "vaapi" => Some(ffmpeg::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI),
        _ => None,
    }
}

/// Wrap our own `ID3D12Device` in an FFmpeg D3D12VA device context.
///
/// Returns `None` when no device pointer is given, the allocation fails, or
/// FFmpeg rejects the device; the caller then falls back to FFmpeg's own
/// device. On success the context owns a reference to the device, which it
/// releases when it is deallocated.
#[cfg(windows)]
unsafe fn external_d3d12_device(
    ht: ffmpeg::ffi::AVHWDeviceType,
    device_ptr: Option<isize>,
) -> Option<*mut ffmpeg::ffi::AVBufferRef> {
    use windows::Win32::Graphics::Direct3D12::ID3D12Device;
    use windows::core::Interface;

    let pointer = device_ptr? as *mut std::ffi::c_void;
    if pointer.is_null() {
        return None;
    }
    // SAFETY: FFmpeg C FFI; `ht` is D3D12VA and the result is checked.
    let mut buf = unsafe { ffmpeg::ffi::av_hwdevice_ctx_alloc(ht) };
    if buf.is_null() {
        return None;
    }

    // SAFETY: `pointer` is a live `ID3D12Device` owned by the renderer. FFmpeg
    // releases the interface when the context is deallocated, so hand it a
    // reference it owns: take one through AddRef and forget it.
    let owned = unsafe { <ID3D12Device as Interface>::from_raw_borrowed(&pointer) }.cloned();
    match owned {
        Some(device) => std::mem::forget(device),
        None => {
            // SAFETY: `buf` came from FFmpeg and is still uninitialized.
            unsafe { ffmpeg::ffi::av_buffer_unref(&mut buf) };
            return None;
        }
    }

    // SAFETY: FFmpeg just allocated both the context and its `hwctx`.
    let initialized = unsafe {
        let hw_ctx = (*buf).data as *mut ffmpeg::ffi::AVHWDeviceContext;
        let d3d12 = (*hw_ctx).hwctx as *mut ffmpeg::ffi::AVD3D12VADeviceContext;
        (*d3d12).device = pointer as *mut _;
        (*d3d12).resource_flags = 32u32;
        (*d3d12).heap_flags = 1u32;
        ffmpeg::ffi::av_hwdevice_ctx_init(buf) >= 0
    };
    if initialized {
        Some(buf)
    } else {
        // SAFETY: `buf` is ours and fully unref'd here.
        unsafe { ffmpeg::ffi::av_buffer_unref(&mut buf) };
        None
    }
}

#[cfg(not(windows))]
unsafe fn external_d3d12_device(
    _ht: ffmpeg::ffi::AVHWDeviceType,
    _device_ptr: Option<isize>,
) -> Option<*mut ffmpeg::ffi::AVBufferRef> {
    None
}

/// Wrap our own `ID3D11Device` in an FFmpeg D3D11VA device context.
/// FFmpeg releases the interface on dealloc, so hand it an AddRef + forget.
#[cfg(windows)]
unsafe fn external_d3d11_device(
    ht: ffmpeg::ffi::AVHWDeviceType,
    device_ptr: Option<isize>,
) -> Option<*mut ffmpeg::ffi::AVBufferRef> {
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;
    use windows::core::Interface;
    let pointer = device_ptr? as *mut std::ffi::c_void;
    if pointer.is_null() {
        return None;
    }
    // SAFETY: FFmpeg C FFI; ht is D3D11VA and result is checked.
    let mut buf = unsafe { ffmpeg::ffi::av_hwdevice_ctx_alloc(ht) };
    if buf.is_null() {
        return None;
    }
    // SAFETY: pointer is a live ID3D11Device owned by the presenter.
    let owned = unsafe { <ID3D11Device as Interface>::from_raw_borrowed(&pointer) }.cloned();
    match owned {
        Some(device) => std::mem::forget(device),
        None => {
            // SAFETY: buf came from FFmpeg, still uninitialized.
            unsafe { ffmpeg::ffi::av_buffer_unref(&mut buf) };
            return None;
        }
    }
    // SAFETY: FFmpeg just allocated context and hwctx; device is first field.
    let initialized = unsafe {
        let hw_ctx = (*buf).data as *mut ffmpeg::ffi::AVHWDeviceContext;
        let d3d11 = (*hw_ctx).hwctx as *mut ffmpeg::ffi::AVD3D11VADeviceContext;
        (*d3d11).device = pointer as *mut _;
        ffmpeg::ffi::av_hwdevice_ctx_init(buf) >= 0
    };
    if initialized {
        Some(buf)
    } else {
        // SAFETY: buf is ours and fully unref'd here.
        unsafe { ffmpeg::ffi::av_buffer_unref(&mut buf) };
        None
    }
}

#[cfg(not(windows))]
unsafe fn external_d3d11_device(
    _ht: ffmpeg::ffi::AVHWDeviceType,
    _device_ptr: Option<isize>,
) -> Option<*mut ffmpeg::ffi::AVBufferRef> {
    None
}

/// Let the decoder's textures live in a shared heap and allow simultaneous
/// access, which the zero-copy import and the shared-handle path both need.
///
/// Does nothing for device types other than D3D12VA.
#[cfg(windows)]
unsafe fn set_d3d12_frame_flags(name: &str, hw_device_ctx: *mut ffmpeg::ffi::AVBufferRef) {
    if name != "d3d12va" || hw_device_ctx.is_null() {
        return;
    }
    // SAFETY: the context exists and belongs to this decoder.
    unsafe {
        let hw_ctx = (*hw_device_ctx).data as *mut ffmpeg::ffi::AVHWDeviceContext;
        let d3d12 = (*hw_ctx).hwctx as *mut ffmpeg::ffi::AVD3D12VADeviceContext;
        (*d3d12).resource_flags = 32u32;
        (*d3d12).heap_flags = 1u32;
    }
}

#[cfg(not(windows))]
unsafe fn set_d3d12_frame_flags(_name: &str, _hw_device_ctx: *mut ffmpeg::ffi::AVBufferRef) {}

/// Decoded surfaces the decoder keeps alive for the renderer.
///
/// A shared frame is handed to the renderer as a raw texture, and the renderer
/// keeps sampling it until the next frame is imported. If nothing holds the
/// `AVFrame`, FFmpeg returns that pool slot to the decoder, which then writes
/// the *next* picture into the texture on screen. Two slots cover the frame
/// being displayed and the one on its way.
#[cfg(windows)]
const HELD_SHARED_FRAMES: usize = 2;

/// Texture frames handed to the D3D11 video presenter.
///
/// The presenter builds its input view from the texture and keeps a clone
/// until the next frame replaces it. Holding only two frames let the decode
/// worker return a pool slot to FFmpeg while the presenter still had a view
/// on it. Eight slots cover the pipe backlog (1), the frame being presented,
/// the presenter's held clone, and several frames of driver latency; pool
/// slots beyond that are returned normally. The `TextureFrame`s dropped in
/// the render thread also Release their AddRef, so the texture itself stays
/// alive while any view exists.
///
/// Playback loops by seeking the same decoder back to the start, so a
/// normal run never closes and reopens its D3D11 device context. The shared
/// device context is serialized across the decode worker and the presenter
/// by D3D11 multithread protection (enabled in `Win32VideoPresenter`):
/// concurrent calls on the immediate/video context crashed amdxx64.dll.
#[cfg(windows)]
const HELD_TEXTURE_FRAMES: usize = 8;

fn is_hw_pixel(fmt: ffmpeg::util::format::Pixel) -> bool {
    matches!(
        fmt,
        ffmpeg::util::format::Pixel::D3D11
            | ffmpeg::util::format::Pixel::D3D11VA_VLD
            | ffmpeg::util::format::Pixel::DXVA2_VLD
            | ffmpeg::util::format::Pixel::VAAPI
            | ffmpeg::util::format::Pixel::CUDA
            | ffmpeg::util::format::Pixel::VULKAN
            | ffmpeg::util::format::Pixel::D3D12
    )
}

/// Probe a video and compute its decode size for `max_height`.
pub fn probe(path: &Path, max_height: u32, hw: HwAccel) -> Result<VideoInfo, MediaError> {
    ffmpeg::init().map_err(|e| MediaError::Decode(format!("ffmpeg init: {e}")))?;
    let ictx = ffmpeg::format::input(path)
        .map_err(|e| MediaError::Decode(format!("opening {}: {e}", path.display())))?;
    let stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| MediaError::Unsupported(format!("no video stream in {}", path.display())))?;
    let params = stream.parameters();
    let codec = ffmpeg::codec::decoder::find(params.id())
        .ok_or_else(|| MediaError::Unsupported(format!("no decoder for {}", path.display())))?;
    let ctx = ffmpeg::codec::context::Context::from_parameters(params.clone())
        .map_err(|e| MediaError::Decode(format!("context: {e}")))?;
    // width/height populated by from_parameters
    let width = // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe { (*ctx.as_ptr()).width as u32 }.max(1);
    let height = // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe { (*ctx.as_ptr()).height as u32 }.max(1);

    let r = stream.avg_frame_rate();
    let fps = if r.denominator() != 0 {
        r.numerator() as f64 / r.denominator() as f64
    } else {
        0.0
    };
    let fps = if fps > 0.0 { fps } else { 30.0 };

    let duration = if ictx.duration() > 0 {
        Some(Duration::from_micros(ictx.duration() as u64))
    } else {
        None
    };

    let source = (width, height);
    let (w, h) = scaled_size(source, max_height);

    let hwaccel = match hw {
        HwAccel::Off => None,
        HwAccel::Auto => hw_candidates()
            .iter()
            .copied()
            .find(|c| hwaccel_works(path, c)),
    };

    let _ = ctx;
    let _ = codec;

    Ok(VideoInfo {
        width: w,
        height: h,
        source,
        fps,
        duration,
        hwaccel,
    })
}

fn hwaccel_works(path: &Path, name: &str) -> bool {
    let Some(ht) = hw_type(name) else {
        return false;
    };
    ffmpeg::init().ok();
    let Ok(mut ictx) = ffmpeg::format::input(path) else {
        return false;
    };
    let Some(stream) = ictx.streams().best(ffmpeg::media::Type::Video) else {
        return false;
    };
    let idx = stream.index();
    let params = stream.parameters();
    let Ok(mut ctx) = ffmpeg::codec::context::Context::from_parameters(params) else {
        return false;
    };
    let mut device_ctx: *mut ffmpeg::ffi::AVBufferRef = std::ptr::null_mut();
    let ret = // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe {
        ffmpeg::ffi::av_hwdevice_ctx_create(&mut device_ctx, ht, std::ptr::null(), std::ptr::null_mut(), 0)
    };
    if ret < 0 || device_ctx.is_null() {
        return false;
    }
    // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe {
        (*ctx.as_mut_ptr()).hw_device_ctx = ffmpeg::ffi::av_buffer_ref(device_ctx);
    }
    let Ok(mut decoder) = ctx.decoder().video() else {
        // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe { ffmpeg::ffi::av_buffer_unref(&mut device_ctx) };
        return false;
    };
    let mut got = false;
    for (s, packet) in ictx.packets() {
        if s.index() != idx {
            continue;
        }
        if decoder.send_packet(&packet).is_err() {
            break;
        }
        let mut frame = ffmpeg::util::frame::video::Video::empty();
        if decoder.receive_frame(&mut frame).is_ok() {
            got = true;
            break;
        }
    }
    // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe { ffmpeg::ffi::av_buffer_unref(&mut device_ctx) };
    got
}

/// A running in-process decoder that yields NV12 frames one at a time.
pub struct VideoDecoder {
    ictx: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    stream_index: usize,
    scaler: Option<ffmpeg::software::scaling::context::Context>,
    target_w: u32,
    target_h: u32,
    hw_device_ctx: *mut ffmpeg::ffi::AVBufferRef,
    external_device: bool,
    /// Hardware frames whose texture the renderer may still be sampling.
    /// Dropping one hands its pool slot back to the decoder.
    #[cfg(windows)]
    held: std::collections::VecDeque<ffmpeg::util::frame::video::Video>,
    /// Set once the size of the decoder's surface pool has been logged.
    pool_logged: bool,
    eof_sent: bool,
    luma_bytes: usize,
    chroma_bytes: usize,
    /// Presentation timestamps of frames returned by `next_frame_with`, so
    /// tests can check the loop seam for duplicate or missing frames.
    #[cfg(test)]
    decoded_pts: Vec<i64>,
}

impl VideoDecoder {
    pub fn open(path: &Path, info: &VideoInfo, device_ptr: Option<isize>) -> Result<Self, MediaError> {
        ffmpeg::init().map_err(|e| MediaError::Decode(format!("ffmpeg init: {e}")))?;
        let ictx = ffmpeg::format::input(path)
            .map_err(|e| MediaError::Decode(format!("opening {}: {e}", path.display())))?;
        let stream = ictx
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or_else(|| MediaError::Unsupported(format!("no video stream in {}", path.display())))?;
        let idx = stream.index();
        let params = stream.parameters();
        let codec = ffmpeg::codec::decoder::find(params.id())
            .ok_or_else(|| MediaError::Unsupported(format!("no decoder for {}", path.display())))?;
        let mut ctx = ffmpeg::codec::context::Context::new_with_codec(codec);
        // copy params
        // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe {
            if ffmpeg::ffi::avcodec_parameters_to_context(ctx.as_mut_ptr(), params.as_ptr()) < 0 {
                return Err(MediaError::Decode("params to context failed".to_owned()));
            }
        }
        let mut hw_device_ctx: *mut ffmpeg::ffi::AVBufferRef = std::ptr::null_mut();
        let mut external_device = false;
        if let Some(name) = info.hwaccel {
            if let Some(ht) = hw_type(name) {
                // When a device pointer is supplied (our wgpu/DX12 device), use
                // it directly instead of letting FFmpeg create its own. This
                // makes decoded frames live on our device, so no shared-handle
                // import is needed (true zero-copy).
                let foreign = if name == "d3d12va" {
                    unsafe { external_d3d12_device(ht, device_ptr) }
                } else if name == "d3d11va" {
                    unsafe { external_d3d11_device(ht, device_ptr) }
                } else {
                    None
                };
                if let Some(buf) = foreign {
                    hw_device_ctx = buf;
                    external_device = true;
                }
                if hw_device_ctx.is_null() {
                    // FFmpeg's own device, and the fallback when ours is rejected.
                    let ret = // SAFETY: FFmpeg C FFI.
unsafe {
                        ffmpeg::ffi::av_hwdevice_ctx_create(&mut hw_device_ctx, ht, std::ptr::null(), std::ptr::null_mut(), 0)
                    };
                    if ret < 0 {
                        hw_device_ctx = std::ptr::null_mut();
                    } else {
                        // SAFETY: the context was created above and is non-null.
                        unsafe { set_d3d12_frame_flags(name, hw_device_ctx) };
                    }
                }
                if !hw_device_ctx.is_null() {
                    // SAFETY: FFmpeg C FFI.
unsafe {
                        (*ctx.as_mut_ptr()).hw_device_ctx = ffmpeg::ffi::av_buffer_ref(hw_device_ctx);
                    }
                }
            }
        }
        let decoder = ctx.decoder().video()
            .map_err(|e| MediaError::Decode(format!("opening decoder: {e}")))?;
        Ok(Self {
            ictx,
            decoder,
            stream_index: idx,
            scaler: None,
            target_w: info.width,
            target_h: info.height,
            hw_device_ctx,
            external_device,
            #[cfg(windows)]
            held: std::collections::VecDeque::with_capacity(HELD_SHARED_FRAMES + 1),
            pool_logged: false,
            eof_sent: false,
            luma_bytes: VideoFrame::luma_bytes(info.width, info.height),
            chroma_bytes: VideoFrame::chroma_bytes(info.width, info.height),
            #[cfg(test)]
            decoded_pts: Vec::new(),
        })
    }

    pub const fn size(&self) -> (u32, u32) {
        (self.target_w, self.target_h)
    }

    pub const fn external_device(&self) -> bool {
        self.external_device
    }

    /// Seek to `seconds` into the stream and flush buffered frames.
    ///
    /// Returns `false` when the container cannot seek or the target is not a
    /// positive finite time; the decoder is then left untouched.
    pub fn seek_to_seconds(&mut self, seconds: f64) -> bool {
        if !seconds.is_finite() || seconds <= 0.0 {
            return false;
        }
        let Some(stream) = self.ictx.streams().best(ffmpeg::media::Type::Video) else {
            return false;
        };
        let start = stream.start_time().max(0);
        let time_base = stream.time_base();
        let numerator = i64::from(time_base.numerator());
        let denominator = i64::from(time_base.denominator()).max(1);
        let offset = (seconds * denominator as f64 / numerator.max(1) as f64).round() as i64;
        let target = start.saturating_add(offset);
        if self.ictx.seek(target, ..target).is_err() {
            return false;
        }
        self.decoder.flush();
        self.eof_sent = false;
        true
    }

    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        self.next_frame_with(None, None)
    }

    /// Decode the next frame and, when running on a hardware decoder, hand back
    /// an OS shared handle to its backing texture instead of copying pixels.
    ///
    /// Returns `Ok(None)` when the stream is exhausted. Returns
    /// `Ok(Some(SharedFrame))` only when a shared handle could be produced;
    /// otherwise the caller should fall back to [`Self::next_frame`].
    #[cfg(windows)]
    pub fn next_shared_frame(&mut self) -> Result<Option<SharedFrame>, MediaError> {
        loop {
            let mut frame = ffmpeg::util::frame::video::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    tracing::debug!("next_shared_frame: received frame format={:?}", frame.format());
                    if !is_hw_pixel(frame.format()) {
                        // Software frame: no shared texture; fall back to CPU path.
                        tracing::debug!("next_shared_frame: software frame, returning None");
                        return Ok(None);
                    }
                    let width = frame.width();
                    let height = frame.height();
                    tracing::debug!(width, height, "next_shared_frame: hw frame");
                    if !self.pool_logged {
                        self.pool_logged = true;
                        // SAFETY: FFmpeg C FFI; the frame owns this context.
                        unsafe {
                            let hwfc = (*frame.as_ptr()).hw_frames_ctx;
                            if !hwfc.is_null() {
                                let fc = (*hwfc).data as *mut ffmpeg::ffi::AVHWFramesContext;
                                tracing::debug!(
                                    initial_pool_size = (*fc).initial_pool_size,
                                    "video: decoder surface pool"
                                );
                            }
                        }
                    }
                    // SAFETY: FFmpeg C FFI; data[0] holds the texture pointer for HW frames.
                    let (texture_ptr, src_subresource) = if frame.format() == ffmpeg::util::format::Pixel::D3D12 {
                        unsafe {
                            let f = (*frame.as_ptr()).data[0] as *mut ffmpeg::ffi::AVD3D12VAFrame;
                            if f.is_null() {
                                (std::ptr::null_mut(), 0usize)
                            } else {
                                // Wait for FFmpeg to finish writing this frame.
                                let fence_raw = (*f).sync_ctx.fence as *mut std::ffi::c_void;
                                let fence_val = (*f).sync_ctx.fence_value;
                                if !fence_raw.is_null() {
                                    use windows::core::Interface;
                                    if let Some(fence) = <windows::Win32::Graphics::Direct3D12::ID3D12Fence as Interface>::from_raw_borrowed(&fence_raw) {
                                        if fence.GetCompletedValue() < fence_val {
                                            let event =
                                                windows::Win32::System::Threading::CreateEventW(
                                                    None,
                                                    false,
                                                    false,
                                                    windows::core::PCWSTR::null(),
                                                );
                                            if let Ok(event) = event {
                                                let _ = fence.SetEventOnCompletion(fence_val, event);
                                                windows::Win32::System::Threading::WaitForSingleObject(
                                                    event,
                                                    0xFFFFFFFF,
                                                );
                                                let _ = windows::Win32::Foundation::CloseHandle(event);
                                            }
                                        }
                                    }
                                }
                                ((*f).texture as *mut std::ffi::c_void, (*f).subresource_index as usize)
                            }
                        }
                    } else {
                        unsafe {
                            (
                                (*frame.as_ptr()).data[0] as *mut std::ffi::c_void,
                                (*frame.as_ptr()).data[1] as usize,
                            )
                        }
                    };
                    if texture_ptr.is_null() {
                        return Ok(None);
                    }
                    let is_d3d12 = frame.format() == ffmpeg::util::format::Pixel::D3D12;
                    // (handle, resource_ptr): shared-handle path vs direct (no copy) path.
                    let (handle, resource_ptr) = if is_d3d12 {
                        if self.external_device {
                            // Direct path: FFmpeg decoded on our device; share the
                            // texture by reference (AddRef) instead of an NT handle.
                            unsafe {
                                // AddRef via the IUnknown vtable.
                                let raw = texture_ptr;
                                let vtable = *(raw as *mut *mut usize);
                                let addref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                                    std::mem::transmute(vtable.add(1).read());
                                addref(raw);
                            }
                            (windows::Win32::Foundation::HANDLE::default(), texture_ptr as isize)
                        } else {
                            let device_ptr = if self.hw_device_ctx.is_null() {
                                std::ptr::null_mut()
                            } else {
                                unsafe {
                                    let hw_ctx = (*self.hw_device_ctx).data as *mut ffmpeg::ffi::AVHWDeviceContext;
                                    let d3d12 = (*hw_ctx).hwctx as *mut ffmpeg::ffi::AVD3D12VADeviceContext;
                                    (*d3d12).device as *mut std::ffi::c_void
                                }
                            };
                            if device_ptr.is_null() {
                                return Ok(None);
                            }
                            (unsafe { create_d3d12_shared_handle(device_ptr, texture_ptr) }?, 0)
                        }
                    } else {
                        // D3D11 path (GPU copy); may fail on this device.
                        let device_ptr = if self.hw_device_ctx.is_null() {
                            std::ptr::null_mut()
                        } else {
                            unsafe {
                                let hw_ctx = (*self.hw_device_ctx).data as *mut ffmpeg::ffi::AVHWDeviceContext;
                                let d3d11 = (*hw_ctx).hwctx as *mut ffmpeg::ffi::AVD3D11VADeviceContext;
                                (*d3d11).device as *mut std::ffi::c_void
                            }
                        };
                        if device_ptr.is_null() {
                            return Ok(None);
                        }
                        (unsafe { create_shared_texture_handle(device_ptr, texture_ptr, src_subresource) }?, 0)
                    };
                    if resource_ptr == 0 && handle.0.is_null() {
                        tracing::debug!("next_shared_frame: failed to create shared handle");
                        return Ok(None);
                    }
                    tracing::debug!(width, height, handle = handle.0 as isize, resource_ptr, "next_shared_frame: success");
                    // Keep the frame (and therefore its pool slot) alive until the
                    // renderer has moved on to a newer texture.
                    self.held.push_back(frame);
                    while self.held.len() > HELD_SHARED_FRAMES {
                        self.held.pop_front();
                    }
                    return Ok(Some(SharedFrame {
                        width,
                        height,
                        handle: handle.0 as isize,
                        resource_ptr,
                    }));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {}
                Err(e) => return Err(MediaError::Decode(format!("receive_frame: {e}"))),
            }

            match self.feed_one_packet() {
                Ok(true) => continue,
                Ok(false) => {
                    if !self.eof_sent {
                        self.decoder.send_eof().ok();
                        self.eof_sent = true;
                        continue;
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    }


            /// Decode next frame on our D3D11 device; pixels stay in GPU texture.
    /// Err when not external D3D11VA (caller falls back to software restart).
    /// At EOF the same decoder seeks back to the start and continues, so a
    /// looping wallpaper never closes and reopens its device context.
    /// `Ok(None)` only when the seek-back fails (caller falls back). Frame
    /// held in pool (cap HELD_TEXTURE_FRAMES).
    #[cfg(windows)]
    pub fn next_texture_frame(&mut self) -> Result<Option<TextureFrame>, MediaError> {
        if !self.external_device {
            return Err(MediaError::Unsupported(
                "texture frames need an external D3D11VA device".to_owned(),
            ));
        }
        loop {
            let mut frame = ffmpeg::util::frame::video::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    let fmt = frame.format();
                    if fmt != ffmpeg::util::format::Pixel::D3D11
                        && fmt != ffmpeg::util::format::Pixel::D3D11VA_VLD
                    {
                        return Err(MediaError::Unsupported(format!(
                            "texture path needs D3D11 frames, got {fmt:?}"
                        )));
                    }
                    // SAFETY: D3D11 HW frames: data[0]=ID3D11Texture2D*, data[1]=slice index.
                    let (texture_ptr, slice) = unsafe {
                        (
                            (*frame.as_ptr()).data[0] as *mut std::ffi::c_void,
                            (*frame.as_ptr()).data[1] as u32,
                        )
                    };
                    if texture_ptr.is_null() {
                        return Err(MediaError::Decode("null D3D11 texture".to_owned()));
                    }
                    // SAFETY: texture is live; AddRef via IUnknown vtable index 1.
                    unsafe {
                        let vtable = *(texture_ptr as *mut *mut usize);
                        let addref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                            std::mem::transmute(vtable.add(1).read());
                        addref(texture_ptr);
                    }
                    let out = TextureFrame {
                        width: frame.width(),
                        height: frame.height(),
                        texture_ptr: texture_ptr as isize,
                        array_slice: slice,
                    };
                    self.held.push_back(frame);
                    while self.held.len() > HELD_TEXTURE_FRAMES {
                        self.held.pop_front();
                    }
                    return Ok(Some(out));
                }
                Err(ffmpeg::Error::Eof) => {
                    match self.rewind_texture_stream() {
                        Ok(true) => continue,
                        Ok(false) => return Ok(None),
                        Err(error) => return Err(error),
                    }
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {}
                Err(e) => return Err(MediaError::Decode(format!("receive_frame: {e}"))),
            }
            match self.feed_one_packet() {
                Ok(true) => continue,
                Ok(false) => {
                    if !self.eof_sent {
                        self.decoder.send_eof().ok();
                        self.eof_sent = true;
                        continue;
                    }
                    match self.rewind_texture_stream() {
                        Ok(true) => continue,
                        Ok(false) => return Ok(None),
                        Err(error) => return Err(error),
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Seek the texture decoder back to the first frame and flush it, so
    /// playback loops without closing and reopening the D3D11 device
    /// context. Returns `Ok(false)` when the container cannot seek; the
    /// caller then falls back instead of spinning. The held pool is
    /// drained first: its frames may still be sampled by the presenter,
    /// and `avcodec_flush_buffers` must not run while the presenter holds
    /// a view on a pool texture. Dropping them here is safe because the
    /// previous frame was already presented (the channel is empty at EOF).
    #[cfg(windows)]
    fn rewind_texture_stream(&mut self) -> Result<bool, MediaError> {
        self.rewind_stream()
    }

    /// Seek the decoder back to the first frame and flush it (shared by the
    /// texture loop and its unit test). Returns `Ok(false)` when the container
    /// cannot seek. The held pool is dropped first on Windows: its frames may
    /// still be sampled by the presenter, and `avcodec_flush_buffers` must not
    /// run while the presenter holds a view on a pool texture.
    fn rewind_stream(&mut self) -> Result<bool, MediaError> {
        #[cfg(windows)]
        self.held.clear();
        let start = self
            .ictx
            .streams()
            .best(ffmpeg::media::Type::Video)
            .map(|stream| stream.start_time())
            .unwrap_or(0)
            .max(0);
        if let Err(error) = self.ictx.seek(start, ..start) {
            tracing::debug!(%error, "texture decoder seek-back failed");
            return Ok(false);
        }
        self.decoder.flush();
        self.eof_sent = false;
        Ok(true)
    }

    pub fn next_frame_with(
        &mut self,
        luma_buf: Option<Vec<u8>>,
        chroma_buf: Option<Vec<u8>>,
    ) -> Result<Option<VideoFrame>, MediaError> {
        loop {
            // Try to receive a decoded frame.
            let mut frame = ffmpeg::util::frame::video::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    #[cfg(test)]
                    self.decoded_pts.push(frame.pts().unwrap_or(-1));
                    // Transfer from HW if needed.
                    let sw_frame = if is_hw_pixel(frame.format()) {
                        let mut sw = ffmpeg::util::frame::video::Video::empty();
                        let ret = // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe {
                            ffmpeg::ffi::av_hwframe_transfer_data(sw.as_mut_ptr(), frame.as_ptr(), 0)
                        };
                        if ret < 0 {
                            return Err(MediaError::Decode(format!("hw transfer failed: {ret}")));
                        }
                        // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe {
                            (*sw.as_mut_ptr()).pts = (*frame.as_ptr()).pts;
                        }
                        sw
                    } else {
                        frame
                    };

                    // Scale to NV12 at target size.
                    if self.scaler.is_none() {
                        let scaler = ffmpeg::software::scaling::context::Context::get(
                            sw_frame.format(),
                            sw_frame.width(),
                            sw_frame.height(),
                            ffmpeg::util::format::Pixel::NV12,
                            self.target_w,
                            self.target_h,
                            ffmpeg::software::scaling::flag::Flags::BILINEAR,
                        )
                        .map_err(|e| MediaError::Decode(format!("scaler: {e}")))?;
                        self.scaler = Some(scaler);
                    }
                    let mut out = ffmpeg::util::frame::video::Video::empty();
                    self.scaler
                        .as_mut()
                        .unwrap()
                        .run(&sw_frame, &mut out)
                        .map_err(|e| MediaError::Decode(format!("scale: {e}")))?;

                    // Extract tight planes.
                    let luma_stride = out.stride(0);
                    let chroma_stride = out.stride(1);
                    let src_luma = out.data(0);
                    let src_chroma = out.data(1);
                    let mut luma = reusable(luma_buf, self.luma_bytes);
                    let mut chroma = reusable(chroma_buf, self.chroma_bytes);
                    for y in 0..self.target_h as usize {
                        let so = y * luma_stride;
                        let doff = y * self.target_w as usize;
                        luma[doff..doff + self.target_w as usize]
                            .copy_from_slice(&src_luma[so..so + self.target_w as usize]);
                    }
                    for y in 0..(self.target_h as usize / 2) {
                        let so = y * chroma_stride;
                        let doff = y * self.target_w as usize;
                        chroma[doff..doff + self.target_w as usize]
                            .copy_from_slice(&src_chroma[so..so + self.target_w as usize]);
                    }
                    return Ok(Some(VideoFrame {
                        width: self.target_w,
                        height: self.target_h,
                        luma,
                        chroma,
                    }));
                }
                Err(ffmpeg::Error::Eof) => {
                    return Ok(None);
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {
                    // need more packets
                }
                Err(e) => {
                    return Err(MediaError::Decode(format!("receive_frame: {e}")));
                }
            }

            // Feed next packet.
            match self.feed_one_packet() {
                Ok(true) => continue,
                Ok(false) => {
                    if !self.eof_sent {
                        self.decoder.send_eof().ok();
                        self.eof_sent = true;
                        continue;
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn feed_one_packet(&mut self) -> Result<bool, MediaError> {
        for (stream, packet) in self.ictx.packets() {
            if stream.index() == self.stream_index {
                self.decoder
                    .send_packet(&packet)
                    .map_err(|e| MediaError::Decode(format!("send_packet: {e}")))?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        if !self.hw_device_ctx.is_null() {
            // SAFETY: FFmpeg C FFI; pointers are valid for the duration of this call.
unsafe { ffmpeg::ffi::av_buffer_unref(&mut self.hw_device_ctx) };
        }
    }
}

fn reusable(buffer: Option<Vec<u8>>, len: usize) -> Vec<u8> {
    match buffer {
        Some(buffer) if buffer.len() == len => buffer,
        _ => vec![0; len],
    }
}

#[cfg(windows)]
unsafe fn create_shared_texture_handle(
    device_ptr: *mut std::ffi::c_void,
    texture_ptr: *mut std::ffi::c_void,
    src_subresource: usize,
) -> Result<HANDLE, MediaError> {
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::core::Interface;

    let device_raw = device_ptr;
    let device = unsafe { <ID3D11Device as Interface>::from_raw_borrowed(&device_raw) }
        .ok_or_else(|| MediaError::Decode("null D3D11 device".to_owned()))?;

    let src_raw = texture_ptr;
    let src_tex = unsafe { <ID3D11Texture2D as Interface>::from_raw_borrowed(&src_raw) }
        .ok_or_else(|| MediaError::Decode("null source texture".to_owned()))?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { src_tex.GetDesc(&mut desc) };
    desc.ArraySize = 1;
    desc.MipLevels = 1;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.CPUAccessFlags = 0;
    desc.BindFlags = 0;
    desc.MiscFlags = 0x2; // D3D11_RESOURCE_MISC_SHARED

    let mut dst: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut dst)) }
        .map_err(|e| MediaError::Decode(format!("CreateTexture2D: {e}")))?;
    let dst_tex = dst.ok_or_else(|| MediaError::Decode("CreateTexture2D returned null".to_owned()))?;

    let context = unsafe { device.GetImmediateContext() }
        .map_err(|e| MediaError::Decode(format!("GetImmediateContext: {e}")))?;
    unsafe {
        context.CopySubresourceRegion(
            &dst_tex,
            0,
            0,
            0,
            0,
            src_tex,
            src_subresource as u32,
            None,
        );
    }

    let dst_raw = dst_tex.as_raw();
    let iunknown = unsafe { <windows::core::IUnknown as Interface>::from_raw_borrowed(&dst_raw) }
        .ok_or_else(|| MediaError::Decode("null destination texture".to_owned()))?;
    let resource: windows::Win32::Graphics::Dxgi::IDXGIResource = iunknown
        .cast()
        .map_err(|e| MediaError::Decode(format!("destination is not a DXGI resource: {e}")))?;
    let handle = unsafe { resource.GetSharedHandle() }
        .map_err(|e| MediaError::Decode(format!("GetSharedHandle: {e}")))?;
    Ok(handle)
}

#[cfg(windows)]
unsafe fn create_d3d12_shared_handle(
    device_ptr: *mut std::ffi::c_void,
    resource_ptr: *mut std::ffi::c_void,
) -> Result<HANDLE, MediaError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    let device_raw = device_ptr;
    let device = unsafe {
        <windows::Win32::Graphics::Direct3D12::ID3D12Device as Interface>::from_raw_borrowed(
            &device_raw,
        )
    }
    .ok_or_else(|| MediaError::Decode("null D3D12 device".to_owned()))?;

    let resource_raw = resource_ptr;
    let resource = unsafe { <ID3D12Resource as Interface>::from_raw_borrowed(&resource_raw) }
        .ok_or_else(|| MediaError::Decode("null D3D12 resource".to_owned()))?;

    let handle = unsafe {
        device.CreateSharedHandle(resource, None, 0x10000000, windows::core::PCWSTR::null())
    };
    let handle = handle.map_err(|e| {
        tracing::debug!("CreateSharedHandle failed: {:?}", e);
        MediaError::Decode(format!("CreateSharedHandle: {e}"))
    })?;
    Ok(handle)
}

#[cfg(test)]
mod inprocess_tests {
    use super::*;

    fn test_asset(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/test")
            .join(name)
    }

    fn drain(decoder: &mut VideoDecoder) {
        while decoder
            .next_frame_with(None, None)
            .expect("software decode must succeed")
            .is_some()
        {}
    }

    #[test]
    fn loop_seek_back_has_no_duplicate_or_missing_timestamps() {
        let path = test_asset("loop-tiny.mp4");
        let info = probe(&path, 0, HwAccel::Off).expect("probe must work on the test clip");
        assert_eq!(info.fps, 30.0);
        assert_eq!(info.source, (96, 64));
        let mut decoder = VideoDecoder::open(&path, &info, None).expect("decoder must open");
        drain(&mut decoder);
        let first = std::mem::take(&mut decoder.decoded_pts);
        assert_eq!(first.len(), 30, "first pass must deliver all 30 frames");
        assert!(decoder.rewind_stream().expect("rewind must not fail"));
        drain(&mut decoder);
        let second = std::mem::take(&mut decoder.decoded_pts);
        assert_eq!(second.len(), 30, "second pass must deliver all 30 frames");
        assert_eq!(second, first, "loop pass must repeat the same timestamps");
        // The seam is last frame of pass 1 -> first frame of pass 2. A repeat
        // or a skip at the seam would show as an equal or double step.
        assert_ne!(second.first(), first.last());
        let step = first[1] - first[0];
        assert!(step > 0, "timestamps must increase");
        for pair in first.windows(2) {
            assert_eq!(pair[1] - pair[0], step, "no gap or duplicate inside a pass");
        }
        // 30 frames at 30 fps span exactly 29 intervals; the pass ends on the
        // last frame and the next pass starts on the first frame, so the seam
        // has neither a repeated frame nor a skipped frame.
        assert_eq!(first[29] - first[0], 29 * step);
        assert_eq!(second[0], first[0]);
    }

    #[test]
    fn corrupt_video_is_reported_as_decode_error() {
        let path = std::env::temp_dir().join(format!(
            "lwe-media-{}-corrupt.mp4",
            std::process::id()
        ));
        std::fs::write(&path, b"this is not a video file").expect("must write corrupt file");
        let error = probe(&path, 0, HwAccel::Off).expect_err("corrupt file must fail to probe");
        assert!(
            matches!(error, MediaError::Decode(_)),
            "corrupt input must be a typed decode error, got {error:?}"
        );
        let _ = std::fs::remove_file(path);
    }
}
