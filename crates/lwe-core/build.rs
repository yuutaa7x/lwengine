//! `lwe-core` build hook: resolve the embedded application version.
//!
//! Release builds pass `LWE_VERSION`/`LWE_RELEASE_TAG` from the git tag (see
//! the Windows Installer workflow). Local builds fall back to the nearest git
//! tag so `lwe status`, `lwe --version`, and `lwe-gui` do not stay at the
//! workspace placeholder version forever; without git/tag metadata they use
//! the Cargo package version.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=LWE_VERSION");
    println!("cargo:rerun-if-env-changed=LWE_RELEASE_TAG");

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for relative in [
        "../../.git/HEAD",
        "../../.git/packed-refs",
        "../../.git/refs/tags",
    ] {
        let path = manifest.join(relative);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    let env_version = std::env::var("LWE_VERSION")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let env_tag = std::env::var("LWE_RELEASE_TAG")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let git_tag = if env_version.is_none() || env_tag.is_none() {
        nearest_git_tag(&manifest)
    } else {
        None
    };

    let tag = env_tag.or(git_tag);
    let version = env_version
        .or_else(|| {
            tag.as_deref()
                .map(|value| value.trim_start_matches('v').to_owned())
        })
        .unwrap_or_else(|| {
            std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned())
        });
    let release_tag = tag.unwrap_or_else(|| "dev".to_owned());

    println!("cargo:rustc-env=LWE_VERSION={version}");
    println!("cargo:rustc-env=LWE_RELEASE_TAG={release_tag}");
}

fn nearest_git_tag(manifest: &PathBuf) -> Option<String> {
    let output = Command::new("git")
        .args(["describe", "--tags", "--abbrev=0"])
        .current_dir(manifest)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let tag = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!tag.is_empty()).then_some(tag)
}
