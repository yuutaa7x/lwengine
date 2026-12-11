//! GPU instance, adapter, and device acquisition.

use crate::RenderError;

/// Owned wgpu instance, device, and queue.
///
/// The instance is kept because surfaces must be created from the same instance
/// that produced the adapter.
#[derive(Debug)]
pub struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Gpu {
    /// Acquire a default adapter and device (blocking), without a surface.
    pub fn new_blocking() -> Result<Self, RenderError> {
        Self::new()
    }

    /// Acquire a default adapter and device without a surface.
    pub fn new() -> Result<Self, RenderError> {
        Self::with_instance(wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        }))
    }

    /// Acquire an adapter and device from an existing instance.
    pub fn with_instance(instance: wgpu::Instance) -> Result<Self, RenderError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        }))
        .ok_or_else(|| {
            RenderError::NoAdapter("no adapter supports the requested power preference".to_owned())
        })?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("lwengine"),
                ..Default::default()
            },
            None,
        ))
        .map_err(|error| RenderError::Device(error.to_string()))?;

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
        })
    }

    pub(crate) fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self {
            instance,
            adapter,
            device,
            queue,
        }
    }

    /// Replace the adapter and device with ones that can present to `surface`.
    ///
    /// A renderer started before any window exists picks an adapter without a
    /// surface, and on some drivers that adapter cannot present at all. This
    /// re-queries the instance until an adapter reports surface formats, so a
    /// wallpaper window never stays black just because of adapter selection.
    pub(crate) fn rebind(&mut self, surface: &wgpu::Surface<'static>) -> Result<(), RenderError> {
        let adapter = self.find_presenting_adapter(surface)?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("lwengine"),
                ..Default::default()
            },
            None,
        ))
        .map_err(|error| RenderError::Device(error.to_string()))?;

        tracing::info!(
            adapter = %adapter.get_info().name,
            backend = ?adapter.get_info().backend,
            "GPU rebound to an adapter that can present to the wallpaper window"
        );
        self.adapter = adapter;
        self.device = device;
        self.queue = queue;
        Ok(())
    }

    fn find_presenting_adapter(
        &self,
        surface: &wgpu::Surface<'static>,
    ) -> Result<wgpu::Adapter, RenderError> {
        let presents =
            |adapter: &wgpu::Adapter| !surface.get_capabilities(adapter).formats.is_empty();

        for force_fallback_adapter in [false, true] {
            let adapter =
                pollster::block_on(self.instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter,
                    compatible_surface: Some(surface),
                }));
            if let Some(adapter) = adapter {
                if presents(&adapter) {
                    return Ok(adapter);
                }
            }
        }

        self.instance
            .enumerate_adapters(wgpu::Backends::PRIMARY)
            .into_iter()
            .find(presents)
            .ok_or_else(|| {
                RenderError::NoAdapter(
                    "no GPU adapter can present to the wallpaper window".to_owned(),
                )
            })
    }

    pub fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.adapter.get_info()
    }
}
