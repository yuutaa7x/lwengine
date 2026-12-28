#![allow(unsafe_code)]
//! Zero-copy import of a shared GPU texture (Windows/DX12 only).
//!
//! The media thread decodes into a D3D11 texture and shares it with the
//! renderer through an NT handle. This module opens that handle on the DX12
//! device owned by wgpu and wraps the resulting resource as a wgpu texture, so
//! the frame is never copied through CPU memory.

use crate::RenderError;

/// Import a shared NT handle as a wgpu NV12 texture on the DX12 backend.
///
/// Returns `None` when the current device is not a DX12 device or the handle
/// could not be opened; callers should fall back to the CPU upload path.
#[cfg(windows)]
pub fn import_shared_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    handle: isize,
) -> Result<wgpu::Texture, RenderError> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    // Open the shared handle on the DX12 device.
    let opened: Option<Result<ID3D12Resource, String>> = unsafe {
        device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
            let hal_dev = match hal_dev {
                Some(d) => d,
                None => return None,
            };
            let mut res: Option<ID3D12Resource> = None;
            let h = HANDLE(handle as *mut _);
            match hal_dev.raw_device().OpenSharedHandle(h, &mut res) {
                Ok(()) => Some(Ok(res.unwrap())),
                Err(e) => Some(Err(format!("open shared handle: {e}"))),
            }
        })
    };
    let resource: ID3D12Resource = match opened {
        Some(Ok(r)) => r,
        Some(Err(e)) => return Err(RenderError::Surface(e)),
        None => return Err(RenderError::Surface("device is not DX12".to_owned())),
    };

    // Wrap the D3D12 resource as a wgpu hal texture, then import it.
    let hal_texture = unsafe {
        device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
            hal_dev.map(|_| {
                wgpu::hal::dx12::Device::texture_from_raw(
                    resource.clone(),
                    wgpu::TextureFormat::NV12,
                    wgpu::TextureDimension::D2,
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    1,
                    1,
                )
            })
        })
    }
    .ok_or_else(|| RenderError::Surface("device is not DX12 or not NV12-capable".to_owned()))?;

    // Close the original NT handle; the imported resource keeps the allocation alive.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(HANDLE(handle as *mut _));
    }

    let desc = wgpu::TextureDescriptor {
        label: Some("video.shared"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::NV12,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
    };

    let texture =
        unsafe { device.create_texture_from_hal::<wgpu::hal::dx12::Api>(hal_texture, &desc) };
    Ok(texture)
}

/// Import a raw (AddRef'd) D3D12 resource pointer as a wgpu NV12 texture.
/// The caller must have AddRef'd the resource; ownership transfers to wgpu.
#[cfg(windows)]
pub fn import_raw_d3d12_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    ptr: isize,
) -> Result<wgpu::Texture, RenderError> {
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::Interface;

    if ptr == 0 {
        return Err(RenderError::Surface("null D3D12 resource".to_owned()));
    }
    let resource: ID3D12Resource =
        unsafe { <ID3D12Resource as Interface>::from_raw(ptr as *mut _) };

    let hal_texture = unsafe {
        device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
            hal_dev.map(|_| {
                wgpu::hal::dx12::Device::texture_from_raw(
                    resource.clone(),
                    wgpu::TextureFormat::NV12,
                    wgpu::TextureDimension::D2,
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    1,
                    1,
                )
            })
        })
    }
    .ok_or_else(|| RenderError::Surface("device is not DX12 or not NV12-capable".to_owned()))?;

    // Drop our owned ref; the texture holds the clone's ref.
    drop(resource);

    let desc = wgpu::TextureDescriptor {
        label: Some("video.shared"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::NV12,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
    };
    let texture =
        unsafe { device.create_texture_from_hal::<wgpu::hal::dx12::Api>(hal_texture, &desc) };
    Ok(texture)
}

/// Import a named D3D11 BGRA8 shared texture (frame tap slot) as a wgpu
/// copy-destination texture on the DX12 backend.
///
/// The producer keeps the named texture alive; this opens it by name, wraps the
/// D3D12 resource, and closes its temporary handle.
#[cfg(windows)]
pub fn import_named_shared_bgra_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    name: &str,
) -> Result<wgpu::Texture, RenderError> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::PCWSTR;

    // `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`, matching the
    // access requested when the D3D11 producer called CreateSharedHandle.
    const SHARED_ACCESS: u32 = 0x8000_0001;
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    let opened: Option<Result<ID3D12Resource, String>> = unsafe {
        device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
            let hal_dev = hal_dev?;
            let raw = hal_dev.raw_device();
            let handle =
                match raw.OpenSharedHandleByName(PCWSTR::from_raw(wide.as_ptr()), SHARED_ACCESS) {
                    Ok(handle) => handle,
                    Err(error) => {
                        return Some(Err(format!("open shared resource by name: {error}")));
                    }
                };
            let mut resource: Option<ID3D12Resource> = None;
            let result = raw.OpenSharedHandle(HANDLE(handle.0), &mut resource);
            // The opened resource holds its own reference; close the handle.
            let _ = CloseHandle(HANDLE(handle.0));
            match result {
                Ok(()) => Some(Ok(resource.expect("OpenSharedHandle returned no resource"))),
                Err(error) => Some(Err(format!("open shared handle: {error}"))),
            }
        })
    };
    let resource: ID3D12Resource = match opened {
        Some(Ok(resource)) => resource,
        Some(Err(error)) => return Err(RenderError::Surface(error)),
        None => return Err(RenderError::Surface("device is not DX12".to_owned())),
    };

    let hal_texture = unsafe {
        device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
            hal_dev.map(|_| {
                wgpu::hal::dx12::Device::texture_from_raw(
                    resource.clone(),
                    wgpu::TextureFormat::Bgra8Unorm,
                    wgpu::TextureDimension::D2,
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    1,
                    1,
                )
            })
        })
    }
    .ok_or_else(|| RenderError::Surface("device is not DX12".to_owned()))?;

    let desc = wgpu::TextureDescriptor {
        label: Some("frame_tap.slot"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let texture =
        unsafe { device.create_texture_from_hal::<wgpu::hal::dx12::Api>(hal_texture, &desc) };
    Ok(texture)
}

#[cfg(not(windows))]
pub fn import_named_shared_bgra_texture(
    _device: &wgpu::Device,
    _width: u32,
    _height: u32,
    _name: &str,
) -> Result<wgpu::Texture, RenderError> {
    Err(RenderError::Surface(
        "frame tap requires Windows".to_owned(),
    ))
}

#[cfg(not(windows))]
pub fn import_raw_d3d12_texture(
    _device: &wgpu::Device,
    _width: u32,
    _height: u32,
    _ptr: isize,
) -> Result<wgpu::Texture, RenderError> {
    Err(RenderError::Surface(
        "zero-copy requires Windows".to_owned(),
    ))
}

#[cfg(not(windows))]
pub fn import_shared_texture(
    _device: &wgpu::Device,
    _width: u32,
    _height: u32,
    _handle: isize,
) -> Result<wgpu::Texture, RenderError> {
    Err(RenderError::Surface(
        "zero-copy requires Windows".to_owned(),
    ))
}
