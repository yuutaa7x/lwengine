//! Embeds `assets/lwengine.ico` into `lwe-gui.exe` on Windows so Explorer, the
//! taskbar, and shortcuts show the LWEngine logo.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/lwengine.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let icon = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("lwengine.ico");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("lwe-gui.rc");
    let obj_path = out_dir.join("lwe-gui-icon.o");
    let escaped = icon.display().to_string().replace('\\', "/");
    std::fs::write(&rc_path, format!("1 ICON \"{escaped}\"\n"))
        .expect("writing the icon resource script");

    let compiled = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        ["rc.exe", "rc"].into_iter().any(|program| {
            Command::new(program)
                .arg("/nologo")
                .arg("/fo")
                .arg(&obj_path)
                .arg(&rc_path)
                .status()
                .is_ok_and(|status| status.success())
        })
    } else {
        ["windres", "x86_64-w64-mingw32-windres"]
            .into_iter()
            .any(|program| {
                Command::new(program)
                    .arg(&rc_path)
                    .arg("-O")
                    .arg("coff")
                    .arg("-o")
                    .arg(&obj_path)
                    .status()
                    .is_ok_and(|status| status.success())
            })
    };
    if compiled {
        println!("cargo:rustc-link-arg-bins={}", obj_path.display());
    } else {
        println!("cargo:warning=could not embed assets/lwengine.ico into lwe-gui.exe");
    }
}
