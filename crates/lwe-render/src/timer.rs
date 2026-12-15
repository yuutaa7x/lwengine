//! GPU frame timing with timestamp queries (NFR-3).
//!
//! NFR-3 bounds the *GPU* time of one frame, which neither frame drops nor CPU
//! time can answer. The renderer brackets one draw with two timestamps and reads
//! the delta back a few frames later.
//!
//! The render thread never waits for a map (INV-5): a new measurement only
//! starts once the previous readback has landed, so at worst every other frame
//! is measured and the queue is never stalled by the timer.

use std::sync::{Arc, Mutex};

/// `begin` and `end`.
const QUERY_COUNT: u32 = 2;
const QUERY_BYTES: u64 = QUERY_COUNT as u64 * 8;

/// Weight of the newest sample in the running average. One frame is noisy; the
/// requirement is about a steady state, not a single frame.
const SMOOTHING: f32 = 0.1;

/// Timestamps around one frame's draw commands. `None` on devices without
/// timestamp support, which keeps the renderer working unchanged there.
pub struct FrameTimer {
    query_set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    /// Filled by the map callback: `false` when the map failed.
    mapped: Option<Arc<Mutex<Option<bool>>>>,
    /// The frame being submitted wrote timestamps.
    measured: bool,
    /// Nanoseconds per timestamp tick, from the queue.
    period_ns: f32,
    /// Running average of the measured frames, in milliseconds.
    avg_ms: f32,
    /// Slowest measured frame, in milliseconds.
    worst_ms: f32,
    samples: u64,
}

impl std::fmt::Debug for FrameTimer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameTimer")
            .field("samples", &self.samples)
            .field("avg_ms", &self.avg_ms)
            .field("worst_ms", &self.worst_ms)
            .finish_non_exhaustive()
    }
}

impl FrameTimer {
    /// Build a timer, or `None` when the device cannot timestamp.
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        let needed =
            wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        if !device.features().contains(needed) {
            return None;
        }
        let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("frame.timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: QUERY_COUNT,
        });
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame.timestamps.resolve"),
            size: QUERY_BYTES,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame.timestamps.readback"),
            size: QUERY_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Some(Self {
            query_set,
            resolve,
            readback,
            mapped: None,
            measured: false,
            period_ns: queue.get_timestamp_period(),
            avg_ms: 0.0,
            worst_ms: 0.0,
            samples: 0,
        })
    }

    /// Averaged GPU time per measured frame, in milliseconds.
    pub(crate) fn average_ms(&self) -> Option<f32> {
        (self.samples > 0).then_some(self.avg_ms)
    }

    /// Slowest measured frame, in milliseconds. Includes the first frames after
    /// a device or pipeline was created.
    pub(crate) fn worst_ms(&self) -> Option<f32> {
        (self.samples > 0).then_some(self.worst_ms)
    }

    /// Write the opening timestamp; returns whether this frame is measured.
    pub(crate) fn begin(&mut self, encoder: &mut wgpu::CommandEncoder) -> bool {
        if self.mapped.is_some() {
            // The previous readback has not landed; do not overwrite it.
            return false;
        }
        encoder.write_timestamp(&self.query_set, 0);
        self.measured = true;
        true
    }

    /// Write the closing timestamp and resolve it into the readback buffer.
    pub(crate) fn end(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if !self.measured {
            return;
        }
        encoder.write_timestamp(&self.query_set, 1);
        encoder.resolve_query_set(&self.query_set, 0..QUERY_COUNT, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, QUERY_BYTES);
    }

    /// Read the previous measurement if the driver finished it, then map the one
    /// that was just submitted. Never blocks: [`wgpu::Maintain::Poll`] only
    /// checks the device.
    pub(crate) fn after_submit(&mut self, device: &wgpu::Device) {
        if let Some(state) = self.mapped.as_ref() {
            let finished = *state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match finished {
                Some(true) => {
                    self.mapped = None;
                    self.read(device);
                }
                Some(false) => self.mapped = None,
                None => {
                    // Still in flight; the next tick tries again.
                    device.poll(wgpu::Maintain::Poll);
                    return;
                }
            }
        }
        if self.measured {
            self.measured = false;
            self.queue_readback(device);
        }
    }

    fn queue_readback(&mut self, device: &wgpu::Device) {
        let state = Arc::new(Mutex::new(None));
        let flag = Arc::clone(&state);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                *flag.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(result.is_ok());
            });
        self.mapped = Some(state);
        device.poll(wgpu::Maintain::Poll);
    }

    fn read(&mut self, device: &wgpu::Device) {
        {
            let data = self.readback.slice(..).get_mapped_range();
            let mut ticks = [0u64; 2];
            for (slot, chunk) in ticks.iter_mut().zip(data.chunks_exact(8)) {
                *slot = u64::from_le_bytes(chunk.try_into().expect("chunks_exact(8)"));
            }
            drop(data);
            self.readback.unmap();
            if ticks[1] > ticks[0] {
                let ms = ticks_to_ms(ticks[1] - ticks[0], self.period_ns);
                self.avg_ms = if self.samples == 0 {
                    ms
                } else {
                    self.avg_ms + SMOOTHING * (ms - self.avg_ms)
                };
                self.worst_ms = self.worst_ms.max(ms);
                self.samples += 1;
            }
        }
        device.poll(wgpu::Maintain::Poll);
    }
}

/// Convert a timestamp delta to milliseconds.
fn ticks_to_ms(ticks: u64, period_ns: f32) -> f32 {
    (ticks as f64 * f64::from(period_ns) / 1_000_000.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_convert_to_milliseconds() {
        assert!((ticks_to_ms(1_000_000, 1.0) - 1.0).abs() < 1e-6);
        assert!((ticks_to_ms(2_500_000, 1.0) - 2.5).abs() < 1e-6);
        // A 100 MHz query clock (10 ns per tick) reporting 3.5 ms.
        assert!((ticks_to_ms(350_000, 10.0) - 3.5).abs() < 1e-6);
    }
}
