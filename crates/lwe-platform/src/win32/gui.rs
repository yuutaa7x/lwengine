//! Safe window helpers for the GUI process.
//!
//! `lwe-gui` embeds eframe/winit, which stops receiving `RedrawRequested` while
//! its native window is hidden in the tray: `Window::request_redraw` relies on
//! `RedrawWindow(RDW_INTERNALPAINT)`, and Windows does not synthesize
//! `WM_PAINT` for hidden windows. A *posted* `WM_PAINT` is still dispatched to
//! the window procedure, so the tray code can wake the event loop through
//! [`wake_hidden_window`] and keep menu actions and status replies flowing
//! while the window is hidden.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_PAINT};

/// Post `WM_PAINT` to `hwnd` so the winit event loop behind it runs another
/// frame even while the window is hidden.
///
/// `hwnd` must be a live top-level window owned by the calling process, or
/// zero (which is ignored and returns `false`). Returns whether the message was
/// queued.
pub fn wake_hidden_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let window = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: the caller passes the HWND of its own live window; PostMessageW
    // only queues a message to that window's thread and does not dereference
    // the handle synchronously.
    unsafe { PostMessageW(Some(window), WM_PAINT, WPARAM(0), LPARAM(0)).is_ok() }
}
