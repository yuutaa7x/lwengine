//! GPU instance, adapter, and device acquisition.

use crate::RenderError;

/// Owned wgpu instance, plus an adapter/device/queue acquired lazily.
///
/// The instance is created up front because surfaces must be created from the
/// same instance that produced the adapter. The adapter and device are *not*
/// created until [`Gpu::ensure_device`] is called with a surface: asking for an
/// adapter before any window exists picks one that may not be able to present,
/// and creating a device for it only to throw it away (see [`Gpu::rebind`])
/// costs startup time and driver memory. Deferring keeps a single device alive.
#[derive(Debug)]
pub struct Gpu {
    instance: wgpu::Instance,
    adapter: Option<wgpu::Adapter>,
    device: Option<wgpu::Device>,
    queue: Option<wgpu::Queue>,
}

impl Gpu {
    /// Create an instance only; the adapter and device follow on first attach.
    pub fn new_blocking() -> Result<Self, RenderError> {
        Self::new()
    }

    /// Create an instance only; the adapter and device follow on first attach.
    pub fn new() -> Result<Self, RenderError> {
        Ok(Self {
            instance: wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::PRIMARY,
                ..Default::default()
            }),
            adapter: None,
            device: None,
            queue: None,
        })
    }

    /// Create from an existing instance; the adapter and device follow later.
    pub fn with_instance(instance: wgpu::Instance) -> Self {
        Self {
            instance,
            adapter: None,
            device: None,
            queue: None,
        }
    }

    pub(crate) fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self {
            instance,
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
        let mut found = None;
        for force_fallback_adapter in [false, true] {
            let adapter =
                pollster::block_on(self.instance.request_adapter(&wgpu::RequestAdapterOptions {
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
        let adapter = match found {
            Some(adapter) => adapter,
            None => self
                .instance
                .enumerate_adapters(wgpu::Backends::PRIMARY)
                .into_iter()
                .find(presents)
                .ok_or_else(|| {
                    RenderError::NoAdapter(
                        "no GPU adapter can present to the wallpaper window".to_owned(),
                    )
                })?,
        };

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
            "GPU bound to an adapter that can present to the wallpaper window"
        );
        self.adapter = Some(adapter);
        self.device = Some(device);
        self.queue = Some(queue);
        Ok(true)
    }

    pub fn instance(&self) -> &wgpu::Instance {
        &self.instance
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
}
