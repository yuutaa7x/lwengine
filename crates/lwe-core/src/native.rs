//! Native window handles owned by platform backends.
//!
//! Backends create the desktop window; the renderer only borrows a handle that
//! satisfies [`raw_window_handle`], so `lwe-render` never imports `windows`,
//! `x11rb`, or `wayland-client` types (see `AGENTS.md`, INV-3).
//!
//! The trait lives in `lwe-core` so both `lwe-platform` and `lwe-render` can
//! agree on it without depending on each other.

use std::fmt;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::monitor::MonitorId;

/// A backend-owned window plus the facts the renderer needs.
///
/// Implementations must keep the underlying handle valid for as long as the
/// [`std::sync::Arc`] is alive. [`size`](Self::size) reports physical pixels.
pub trait NativeWindow: HasWindowHandle + HasDisplayHandle + fmt::Debug + Send + Sync {
    /// Client area size in physical pixels.
    fn size(&self) -> (u32, u32);

    /// Monitor this window covers.
    fn monitor(&self) -> &MonitorId;

    /// Whether the underlying window still exists.
    ///
    /// The desktop shell can destroy our window at any time (explorer restart,
    /// resolution change). The renderer must not touch a dead surface, so it
    /// asks before configuring or presenting.
    fn is_alive(&self) -> bool {
        true
    }
}
