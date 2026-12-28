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
pub mod update;

/// Version resolved by `build.rs`: `LWE_VERSION` for release builds, the
/// nearest git tag for local builds, or the package version as fallback.
pub const VERSION: &str = env!("LWE_VERSION");

/// Release tag resolved by `build.rs`: `LWE_RELEASE_TAG`, the nearest git tag,
/// or `dev` when building outside a tagged checkout.
pub const RELEASE_TAG: &str = env!("LWE_RELEASE_TAG");
