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
    let rc_content = format!(
        "1 ICON \"{escaped}\"\n\
\n\
1 VERSIONINFO\n\
FILEVERSION 0,1,0,0\n\
PRODUCTVERSION 0,1,0,0\n\
FILEOS 0x40004\n\
FILETYPE 0x1\n\
{{\n\
  BLOCK \"StringFileInfo\"\n\
  {{\n\
    BLOCK \"040904B0\"\n\
    {{\n\
      VALUE \"FileDescription\", \"LWEngine GUI\"\n\
      VALUE \"ProductName\", \"LWEngine\"\n\
      VALUE \"CompanyName\", \"LWEngine\"\n\
      VALUE \"FileVersion\", \"0.1.0\"\n\
      VALUE \"ProductVersion\", \"0.1.0\"\n\
      VALUE \"OriginalFilename\", \"lwe-gui.exe\"\n\
      VALUE \"InternalName\", \"lwe-gui\"\n\
    }}\n\
  }}\n\
  BLOCK \"VarFileInfo\"\n\
  {{\n\
    VALUE \"Translation\", 0x409, 1200\n\
  }}\n\
}}\n"
    );
    std::fs::write(&rc_path, rc_content)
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
