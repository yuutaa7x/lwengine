//! Embeds the Per-Monitor V2 DPI awareness manifest in `lwed.exe` (FR-3.3).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=lwed.exe.manifest");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"))
        .join("lwed.exe.manifest");
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        return;
    }

    // GNU toolchains link the manifest as a COFF resource object (RT_MANIFEST = 24).
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("lwed.rc");
    let obj_path = out_dir.join("lwed-manifest.o");
    let escaped = manifest.display().to_string().replace('\\', "/");
    let rc = format!("1 24 \"{escaped}\"\n");
    std::fs::write(&rc_path, rc).expect("writing the manifest resource script");

    let windres = ["windres", "x86_64-w64-mingw32-windres"]
        .into_iter()
        .find(|program| {
            Command::new(program)
                .arg("--version")
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        })
        .unwrap_or("windres");
    let status = Command::new(windres)
        .arg(&rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj_path)
        .status();
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", obj_path.display());
        }
        other => {
            println!(
                "cargo:warning=could not embed the DPI awareness manifest ({other:?}); runtime fallback will be used"
            );
        }
    }
}
