//! GPU instance, adapter, and device acquisition.
#![allow(unsafe_code)]

use crate::RenderError;

/// Device features this build asks for, limited to what the adapter offers.
///
/// - `TEXTURE_FORMAT_NV12`: zero-copy video frames are NV12 textures.
/// - Timestamp queries: GPU frame timing for NFR-3. A device without them
///   still renders; the daemon then reports no GPU time instead of a wrong one.
pub(crate) fn requested_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    let offered = adapter.features();
    let mut features = wgpu::Features::empty();
    if offered.contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
        features |= wgpu::Features::TEXTURE_FORMAT_NV12;
    }
    let timestamps =
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    if offered.contains(timestamps) {
        features |= timestamps;
    }
    features
}

/// Owned wgpu instance, plus an adapter/device/queue acquired lazily.
///
/// Every GPU resource is created on demand: the instance, then the adapter and
/// device for the first surface that needs them. A daemon that only shows
/// still images never creates any of them, which keeps the GPU driver's memory
/// (a fixed ~200 MB on some integrated GPUs) out of the process. All of it can
/// be dropped again with [`Gpu::release_device`] when no content needs the GPU.
#[derive(Debug)]
pub struct Gpu {
    instance: Option<wgpu::Instance>,
    adapter: Option<wgpu::Adapter>,
    device: Option<wgpu::Device>,
    queue: Option<wgpu::Queue>,
}

impl Gpu {
    /// Create an instance and a device that is not bound to any surface.
    ///
    /// Used by tools (the benchmark harness) that render offscreen and never
    /// present to a window.
    pub fn new_blocking() -> Result<Self, RenderError> {
        let mut gpu = Self::new()?;
        gpu.ensure_instance();
        gpu.ensure_device_without_surface()?;
        Ok(gpu)
    }

    /// Holder with no GPU resources; everything follows on first use.
    pub fn new() -> Result<Self, RenderError> {
        Ok(Self {
            instance: None,
            adapter: None,
            device: None,
            queue: None,
        })
    }

    /// Wrap an existing instance; the adapter and device follow later.
    pub fn with_instance(instance: wgpu::Instance) -> Self {
        Self {
            instance: Some(instance),
            adapter: None,
            device: None,
            queue: None,
        }
    }

    /// Create the wgpu instance if it does not exist yet.
    pub(crate) fn ensure_instance(&mut self) -> &wgpu::Instance {
        self.instance.get_or_insert_with(|| {
            wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::PRIMARY,
                ..Default::default()
            })
        })
    }

    /// Pick an adapter that can render offscreen and create a device for it.
    /// Prefer D3D12 so FFmpeg's D3D12VA shared-texture path can be used.
    fn ensure_device_without_surface(&mut self) -> Result<(), RenderError> {
        let instance = self.ensure_instance();
        // Try the normal request first; if it returns a non-D3D12 adapter,
        // fall back to an explicit D3D12 adapter from enumerate.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        }))
        .ok_or_else(|| RenderError::NoAdapter("no GPU adapter is available".to_owned()))?;
        let adapter = if cfg!(windows) && adapter.get_info().backend != wgpu::Backend::Dx12 {
            instance
                .enumerate_adapters(wgpu::Backends::DX12)
                .into_iter()
                .find(|a| a.get_info().backend == wgpu::Backend::Dx12)
                .unwrap_or(adapter)
        } else {
            adapter
        };
        self.create_device(adapter)
    }

    /// Drop the device, queue, adapter and instance.
    ///
    /// Surfaces created from the instance must be dropped first. The next
    /// [`Gpu::ensure_device`] builds everything again from scratch.
    pub(crate) fn release_device(&mut self) {
        self.queue = None;
        self.device = None;
        self.adapter = None;
        self.instance = None;
    }

    pub(crate) fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self {
            instance: Some(instance),
            adapter: Some(adapter),
            device: Some(device),
            queue: Some(queue),
        }
    }

    /// Make sure an adapter and device that can present to `surface` exist.
    ///
    /// Returns `true` when a (re)bind happened and existing targets must be
    /// reset. The first call always creates them from the surface; later calls
    /// rebind only when the current adapter cannot present.
    pub(crate) fn ensure_device(
        &mut self,
        surface: &wgpu::Surface<'static>,
    ) -> Result<bool, RenderError> {
        let presents =
            |adapter: &wgpu::Adapter| !surface.get_capabilities(adapter).formats.is_empty();

        if let (Some(adapter), Some(_)) = (self.adapter.as_ref(), self.device.as_ref()) {
            if presents(adapter) {
                return Ok(false);
            }
        }

        // Find an adapter that can present to this surface.
        // Prefer D3D12 so the shared-texture decode path works.
        let mut found = None;
        if cfg!(windows) {
            for force_fallback_adapter in [false, true] {
                let instance = self.ensure_instance();
                let adapter =
                    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::HighPerformance,
                        force_fallback_adapter,
                        compatible_surface: Some(surface),
                    }));
                if let Some(adapter) = adapter {
                    if presents(&adapter) {
                        found = Some(adapter);
                        break;
                    }
                }
            }
            if found.is_none() || found.as_ref().unwrap().get_info().backend != wgpu::Backend::Dx12
            {
                // Fall back to an explicit D3D12 adapter if the first pass did
                // not yield one.
                let instance = self.ensure_instance();
                if let Some(d3d12) = instance
                    .enumerate_adapters(wgpu::Backends::DX12)
                    .into_iter()
                    .find(|a| {
                        a.get_info().backend == wgpu::Backend::Dx12
                            && !surface.get_capabilities(a).formats.is_empty()
                    })
                {
                    found = Some(d3d12);
                }
            }
        }
        let Some(adapter) = found else {
            if let Some(adapter) = self
                .ensure_instance()
                .enumerate_adapters(wgpu::Backends::PRIMARY)
                .into_iter()
                .find(presents)
            {
                return self.finish_bind(adapter);
            }
            return Err(RenderError::NoAdapter(
                "no GPU adapter can present to the wallpaper window".to_owned(),
            ));
        };
        self.finish_bind(adapter)
    }

    /// Create the device for `adapter` and record the bind.
    fn finish_bind(&mut self, adapter: wgpu::Adapter) -> Result<bool, RenderError> {
        self.create_device(adapter)?;
        Ok(true)
    }

    fn create_device(&mut self, adapter: wgpu::Adapter) -> Result<(), RenderError> {
        let features = requested_features(&adapter);
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("lwengine"),
                required_features: features,
                // NFR-4: the default allocator policy reserves large
                // device-memory blocks (measured ~120 MB more at 1080p); a
                // wallpaper prefers small blocks over peak throughput.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            },
            None,
        ))
        .map_err(|error| RenderError::Device(error.to_string()))?;

        tracing::info!(
            adapter = %adapter.get_info().name,
            backend = ?adapter.get_info().backend,
            "GPU device created"
        );
        self.adapter = Some(adapter);
        self.device = Some(device);
        self.queue = Some(queue);
        Ok(())
    }

    pub fn instance(&mut self) -> &wgpu::Instance {
        self.ensure_instance()
    }

    pub fn adapter(&self) -> &wgpu::Adapter {
        self.adapter
            .as_ref()
            .expect("GPU adapter not initialized; call ensure_device first")
    }

    pub fn device(&self) -> &wgpu::Device {
        self.device
            .as_ref()
            .expect("GPU device not initialized; call ensure_device first")
    }

    pub fn queue(&self) -> &wgpu::Queue {
        self.queue
            .as_ref()
            .expect("GPU queue not initialized; call ensure_device first")
    }

    /// True when a device exists and can be used for rendering.
    pub fn has_device(&self) -> bool {
        self.device.is_some()
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.adapter
            .as_ref()
            .map(|a| a.get_info())
            .unwrap_or_else(|| wgpu::AdapterInfo {
                name: "uninitialized".to_owned(),
                vendor: 0,
                device: 0,
                device_type: wgpu::DeviceType::Other,
                driver: String::new(),
                driver_info: String::new(),
                backend: wgpu::Backend::Empty,
            })
    }

    /// Raw `ID3D12Device` pointer of the wgpu device, for FFmpeg's D3D12VA
    /// device context.
    ///
    /// `raw_device()` hands back the windows-rs wrapper; the COM pointer the
    /// callers need is the one stored *inside* it, so take `as_raw()`.
    #[cfg(windows)]
    pub fn raw_d3d12_device(&self) -> Option<isize> {
        use windows::core::Interface as _;
        let device = self.device.as_ref()?;
        unsafe {
            device.as_hal::<wgpu::hal::dx12::Api, _, _>(|hal_dev| {
                hal_dev.map(|d| d.raw_device().as_raw() as isize)
            })
        }
    }
}
