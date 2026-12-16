//! OS-agnostic domain layer for LWEngine.
//!
//! This crate must not depend on any platform, GPU, or codec crate. Platform
//! integration lives in `lwe-platform`, rendering in `lwe-render`, and media
//! decoding in `lwe-media`.

pub mod assignment;
pub mod config;
pub mod ipc;
pub mod logging;
pub mod monitor;
pub mod native;
pub mod paths;
pub mod policy;
pub mod resolve;
pub mod supervisor;

/// Version of the `lwe` / `lwed` binaries.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
