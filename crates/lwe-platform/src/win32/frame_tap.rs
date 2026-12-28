//! Cross-process frame tap: two named D3D11 BGRA8 shared textures plus a small
//! named file mapping carrying the active slot's sequence number.
//!
//! Consumers (WacOS) open the slot textures by name with
//! `ID3D11Device1::OpenSharedResourceByName` and map the header by name. Each
//! slot is guarded by an `IDXGIKeyedMutex`, so a consumer never samples a slot
//! while the producer is copying into it. The producer never waits indefinitely:
//! a busy slot only skips that tap frame.

#![allow(unsafe_code)]

use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device1,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIKeyedMutex, IDXGIResource1};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::{Interface, PCWSTR};

use crate::PlatformError;

/// Header magic: ASCII "LWET".
const MAGIC: u32 = 0x4C57_4554;
const VERSION: u32 = 1;
const FORMAT_BGRA8: u32 = 0;
const HEADER_BYTES: usize = 32;

/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`.
const SHARED_ACCESS: u32 = 0x8000_0001;

/// Named mapping visible to processes in the current session.
pub(super) const MAPPING_NAME: &str = "Local\\LWEngine.FrameTap.v1";
/// Stable names of the two shared texture ring slots.
pub(super) const SLOT_NAMES: [&str; 2] = [
    "Local\\LWEngine.FrameTap.v1.Slot0",
    "Local\\LWEngine.FrameTap.v1.Slot1",
];

/// Shared header layout. Six `u32` fields keep `seq` at offset 24 and the
/// whole header at 32 bytes.
#[repr(C)]
struct TapHeader {
    magic: AtomicU32,
    version: AtomicU32,
    active: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    format: AtomicU32,
    seq: AtomicU64,
}

const _: () = assert!(std::mem::size_of::<TapHeader>() == HEADER_BYTES);
const _: () = assert!(std::mem::offset_of!(TapHeader, seq) == 24);

/// Producer-side frame tap resources.
pub(super) struct Win32FrameTap {
    width: u32,
    height: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _textures: [ID3D11Texture2D; 2],
    shared_handles: [HANDLE; 2],
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    header: *mut TapHeader,
    seq: u64,
    active: bool,
    announced: bool,
    video_error: bool,
    /// Slot textures and their keyed mutexes opened on the video presenter's
    /// D3D11 device (if used).
    video_slots: Option<(isize, [ID3D11Texture2D; 2], [IDXGIKeyedMutex; 2])>,
}

// SAFETY: the tap is owned by the render thread. COM interfaces and the mapping
// view are only touched from that thread; the raw header pointer is tied to
// `view` and never shared across threads concurrently.
unsafe impl Send for Win32FrameTap {}

impl fmt::Debug for Win32FrameTap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Win32FrameTap")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

impl Win32FrameTap {
    pub(super) fn new(width: u32, height: u32) -> Result<Self, PlatformError> {
        if width == 0 || height == 0 {
            return Err(PlatformError::Other(
                "frame tap size must be non-zero".to_owned(),
            ));
        }

        let feature_levels = [
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_10_1,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut chosen = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
        // SAFETY: all out-pointers are valid locals and `feature_levels` is live.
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
        .map_err(|e| PlatformError::Other(format!("creating frame tap D3D11 device: {e}")))?;
        let device = device
            .ok_or_else(|| PlatformError::Other("frame tap D3D11 device missing".to_owned()))?;
        let context = context
            .ok_or_else(|| PlatformError::Other("frame tap D3D11 context missing".to_owned()))?;
        let device1: ID3D11Device1 = device
            .cast()
            .map_err(|e| PlatformError::Other(format!("frame tap needs ID3D11Device1: {e}")))?;
        let _ = device1;

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0
                | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };

        let mut textures: Vec<ID3D11Texture2D> = Vec::with_capacity(2);
        let mut handles: Vec<HANDLE> = Vec::with_capacity(2);
        for name in SLOT_NAMES {
            let mut texture: Option<ID3D11Texture2D> = None;
            // SAFETY: `desc` and the out-pointer are valid locals.
            let created = unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) };
            if let Err(error) = created {
                close_handles(&handles);
                return Err(PlatformError::Other(format!(
                    "creating frame tap texture: {error}"
                )));
            }
            let texture = texture.ok_or_else(|| {
                close_handles(&handles);
                PlatformError::Other("CreateTexture2D returned no frame tap texture".to_owned())
            })?;
            let resource: IDXGIResource1 = match texture.cast() {
                Ok(resource) => resource,
                Err(error) => {
                    close_handles(&handles);
                    return Err(PlatformError::Other(format!(
                        "querying IDXGIResource1 for frame tap: {error}"
                    )));
                }
            };
            let wide = wide_name(name);
            // SAFETY: the name is NUL terminated and outlives the call; no
            // security attributes are requested.
            let handle = match unsafe {
                resource.CreateSharedHandle(None, SHARED_ACCESS, PCWSTR::from_raw(wide.as_ptr()))
            } {
                Ok(handle) => handle,
                Err(error) => {
                    close_handles(&handles);
                    return Err(PlatformError::Other(format!(
                        "creating named frame tap handle: {error}"
                    )));
                }
            };
            textures.push(texture);
            handles.push(handle);
        }
        let textures: [ID3D11Texture2D; 2] = match textures.try_into() {
            Ok(pair) => pair,
            Err(_) => unreachable!("two textures were pushed"),
        };
        let shared_handles: [HANDLE; 2] = match handles.try_into() {
            Ok(pair) => pair,
            Err(_) => unreachable!("two handles were pushed"),
        };

        let mapping_name = wide_name(MAPPING_NAME);
        // SAFETY: `INVALID_HANDLE_VALUE` backs the mapping with the page file;
        // the NUL-terminated name outlives the call.
        let mapping = match unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                HEADER_BYTES as u32,
                PCWSTR::from_raw(mapping_name.as_ptr()),
            )
        } {
            Ok(mapping) => mapping,
            Err(error) => {
                close_handles(&shared_handles);
                return Err(PlatformError::Other(format!(
                    "creating frame tap mapping: {error}"
                )));
            }
        };
        // SAFETY: the mapping handle is valid and the size matches the header.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, HEADER_BYTES) };
        if view.Value.is_null() {
            // SAFETY: the mapping handle was created above.
            unsafe {
                let _ = CloseHandle(mapping);
            }
            close_handles(&shared_handles);
            return Err(PlatformError::Other(
                "MapViewOfFile returned null for frame tap".to_owned(),
            ));
        }
        let header = view.Value.cast::<TapHeader>();
        // SAFETY: MapViewOfFile zero-initialized the page-file-backed section
        // and the view is at least `HEADER_BYTES` bytes.
        unsafe {
            header.write(TapHeader {
                magic: AtomicU32::new(MAGIC),
                version: AtomicU32::new(VERSION),
                active: AtomicU32::new(0),
                width: AtomicU32::new(width),
                height: AtomicU32::new(height),
                format: AtomicU32::new(FORMAT_BGRA8),
                seq: AtomicU64::new(0),
            });
        }

        let tap = Self {
            width,
            height,
            device,
            context,
            _textures: textures,
            shared_handles,
            mapping,
            view,
            header,
            seq: 0,
            active: false,
            announced: false,
            video_error: false,
            video_slots: None,
        };
        tracing::info!(
            width,
            height,
            mapping = MAPPING_NAME,
            "shared frame tap created"
        );
        Ok(tap)
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    pub(super) fn height(&self) -> u32 {
        self.height
    }

    pub(super) fn seq(&self) -> u64 {
        self.seq
    }

    /// Publish the sequence for a frame that has already been copied into slot
    /// `sequence % 2` by the wgpu renderer.
    pub(super) fn publish(&mut self, sequence: u64) {
        self.seq = sequence;
        let was_active = self.active;
        self.active = true;
        // SAFETY: `header` points to the live mapped header for this tap.
        unsafe {
            (*self.header).seq.store(sequence, Ordering::Release);
            (*self.header).active.store(1, Ordering::Release);
        }
        if !was_active || !self.announced {
            self.announced = true;
            tracing::info!(
                sequence,
                slot = sequence % 2,
                width = self.width,
                height = self.height,
                "frame tap first frame published"
            );
        } else if sequence % 300 == 0 {
            tracing::debug!(
                sequence,
                slot = sequence % 2,
                width = self.width,
                height = self.height,
                "frame tap publishing"
            );
        }
    }

    /// Mark the tap inactive; consumers fall back to their own wallpaper.
    pub(super) fn clear(&mut self) {
        let was_active = self.active;
        self.active = false;
        // SAFETY: `header` points to the live mapped header for this tap.
        unsafe {
            (*self.header).active.store(0, Ordering::Release);
        }
        if was_active {
            tracing::info!(sequence = self.seq, "frame tap cleared");
        }
    }

    /// Copy `source` (on another D3D11 device) into the next ring slot and
    /// publish its sequence. Used by the native video presenter, which does not
    /// render through wgpu.
    pub(super) fn capture_from_device(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
    ) {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out-parameter.
        unsafe { source.GetDesc(&mut desc) };
        if desc.Width != self.width || desc.Height != self.height {
            if !self.video_error {
                self.video_error = true;
                tracing::warn!(
                    frame = ?(desc.Width, desc.Height),
                    tap = ?(self.width, self.height),
                    "frame tap video size mismatch; capture skipped"
                );
            }
            return;
        }
        let raw_device = Interface::as_raw(device) as isize;
        if self
            .video_slots
            .as_ref()
            .is_none_or(|(known, _, _)| *known != raw_device)
        {
            let device1: ID3D11Device1 = match device.cast() {
                Ok(device1) => device1,
                Err(error) => {
                    if !self.video_error {
                        self.video_error = true;
                        tracing::warn!(%error, "video device is not ID3D11Device1; frame tap skipped");
                    }
                    return;
                }
            };
            let mut slots = Vec::with_capacity(2);
            let mut mutexes = Vec::with_capacity(2);
            for name in SLOT_NAMES {
                let wide = wide_name(name);
                // SAFETY: the name is NUL terminated and outlives the call.
                let opened: windows::core::Result<ID3D11Texture2D> = unsafe {
                    device1.OpenSharedResourceByName(PCWSTR::from_raw(wide.as_ptr()), SHARED_ACCESS)
                };
                match opened {
                    Ok(texture) => {
                        let Ok(mutex) = texture.cast::<IDXGIKeyedMutex>() else {
                            if !self.video_error {
                                self.video_error = true;
                                tracing::warn!(
                                    slot = name,
                                    "frame tap slot has no keyed mutex; capture skipped"
                                );
                            }
                            return;
                        };
                        slots.push(texture);
                        mutexes.push(mutex);
                    }
                    Err(error) => {
                        if !self.video_error {
                            self.video_error = true;
                            tracing::warn!(%error, slot = name, "opening frame tap slot for video failed; capture skipped");
                        }
                        return;
                    }
                }
            }
            let Ok(slots) =
                <Vec<ID3D11Texture2D> as TryInto<[ID3D11Texture2D; 2]>>::try_into(slots)
            else {
                return;
            };
            let Ok(mutexes) =
                <Vec<IDXGIKeyedMutex> as TryInto<[IDXGIKeyedMutex; 2]>>::try_into(mutexes)
            else {
                return;
            };
            self.video_slots = Some((raw_device, slots, mutexes));
            self.video_error = false;
            tracing::info!(
                width = self.width,
                height = self.height,
                "frame tap video slots opened"
            );
        }
        let next = self.seq + 1;
        let index = (next % 2) as usize;
        let Some((_, slots, mutexes)) = self.video_slots.as_ref() else {
            return;
        };
        // Each slot's mutex key is the last sequence written to it. The producer
        // takes that previous key again with timeout 0: if no consumer holds the
        // slot it succeeds immediately, and if WacOS is still reading it we skip
        // this tap frame instead of stalling the video render thread.
        let previous_key = next.saturating_sub(2);
        // SAFETY: the mutex belongs to the shared slot texture; timeout 0 makes
        // the call non-blocking.
        if unsafe { mutexes[index].AcquireSync(previous_key, 0) }.is_err() {
            return;
        }
        // SAFETY: both textures live on `device` and have matching size and
        // format; the immediate context is owned by the render thread.
        unsafe {
            context.CopyResource(&slots[index], source);
        }
        // SAFETY: the mutex belongs to the shared slot texture just copied. Do
        // not call Flush while holding the key: Present submits the copy+release
        // in order and a stalled GPU can never block the render thread here.
        if unsafe { mutexes[index].ReleaseSync(next) }.is_err() {
            return;
        }
        self.publish(next);
    }
}

impl Drop for Win32FrameTap {
    fn drop(&mut self) {
        // SAFETY: `header` belongs to the mapping view still held here.
        unsafe {
            (*self.header).active.store(0, Ordering::Release);
        }
        // SAFETY: `view` and `mapping` were returned by MapViewOfFile and
        // CreateFileMappingW and are released exactly once here.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
        close_handles(&self.shared_handles);
        let _ = &self.device;
        let _ = &self.context;
        let _ = &self._textures;
    }
}

fn close_handles(handles: &[HANDLE]) {
    for handle in handles {
        // SAFETY: each handle is an owned named shared handle created for this
        // tap; closing it once drops this process's reference.
        unsafe {
            let _ = CloseHandle(*handle);
        }
    }
}

fn wide_name(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_thirty_two_bytes_with_seq_at_24() {
        assert_eq!(std::mem::size_of::<TapHeader>(), 32);
        assert_eq!(std::mem::offset_of!(TapHeader, seq), 24);
        assert_eq!(HEADER_BYTES, 32);
    }

    #[test]
    fn slot_names_are_distinct_and_session_local() {
        assert_ne!(SLOT_NAMES[0], SLOT_NAMES[1]);
        assert!(SLOT_NAMES[0].starts_with("Local\\"));
        assert!(SLOT_NAMES[1].starts_with("Local\\"));
    }
}
