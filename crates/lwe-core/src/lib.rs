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

/// Version embedded from the release tag at package time (`LWE_VERSION`), or
/// the workspace package version for local builds.
pub const VERSION: &str = match option_env!("LWE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Release tag embedded at package time (`LWE_RELEASE_TAG`), or `dev` for
/// local builds that were not produced from a git tag.
pub const RELEASE_TAG: &str = match option_env!("LWE_RELEASE_TAG") {
    Some(tag) => tag,
    None => "dev",
};
