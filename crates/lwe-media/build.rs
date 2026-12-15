//! Delay-load the FFmpeg DLLs on `windows-gnu` (NFR-4).
//!
//! The daemon links FFmpeg only for in-process video decode. A normal import
//! table makes Windows load every FFmpeg DLL at process start, which costs
//! ~24 MB of working set even when the wallpaper is not a video. This script
//! replaces the import libraries with delay-import libraries (made with
//! `dlltool --output-delaylib`), so the DLLs load on the first FFmpeg call.
//!
//! Delay-import libraries live in `OUT_DIR`, whose search path Cargo puts
//! before `FFMPEG_DIR/lib`. When `FFMPEG_DIR` is missing or the tool is not
//! available, the script warns and leaves the normal import libraries in
//! place; the build still works, just without the lazy load.
//!
//! Only runs for the `video-ffmpeg` feature on `windows-gnu`. MSVC and other
//! platforms are untouched.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// FFmpeg import libraries `ffmpeg-next` links by default.
const LIBS: &[&str] = &[
    "avutil",
    "avcodec",
    "avformat",
    "avdevice",
    "avfilter",
    "swscale",
    "swresample",
];

fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=DLLTOOL");
    println!("cargo:rerun-if-changed=build.rs");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let video = env::var_os("CARGO_FEATURE_VIDEO_FFMPEG").is_some();
    if !(video && os == "windows" && target_env == "gnu") {
        return;
    }

    if let Err(err) = delay_load() {
        println!("cargo:warning=delay-load FFmpeg skipped: {err}");
    }
}

fn delay_load() -> Result<(), String> {
    let ffmpeg_dir = env::var_os("FFMPEG_DIR")
        .map(PathBuf::from)
        .ok_or("FFMPEG_DIR is not set")?;
    let lib_dir = if ffmpeg_dir.join("lib").is_dir() {
        ffmpeg_dir.join("lib")
    } else {
        ffmpeg_dir.clone()
    };
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let dlltool = find_dlltool()?;

    let mut generated = 0usize;
    for lib in LIBS {
        let import_lib = lib_dir.join(format!("lib{lib}.dll.a"));
        if !import_lib.is_file() {
            continue;
        }
        let dll_name = identify_dll(&dlltool, &import_lib)?;
        let dll_path = find_dll(&ffmpeg_dir, &lib_dir, &dll_name)
            .ok_or_else(|| format!("DLL {dll_name} not found under {}", ffmpeg_dir.display()))?;
        let bytes = fs::read(&dll_path).map_err(|e| format!("read {}: {e}", dll_path.display()))?;
        let names = export_names(&bytes).map_err(|e| format!("{}: {e}", dll_path.display()))?;
        if names.is_empty() {
            return Err(format!("{} has no exports", dll_path.display()));
        }

        let def_path = out_dir.join(format!("{lib}.def"));
        let mut def = format!("LIBRARY \"{dll_name}\"\nEXPORTS\n");
        for name in &names {
            def.push_str(name);
            def.push('\n');
        }
        fs::write(&def_path, def).map_err(|e| format!("write {}: {e}", def_path.display()))?;

        let delay_lib = out_dir.join(format!("lib{lib}.dll.a"));
        let status = Command::new(&dlltool)
            .arg("-y")
            .arg(&delay_lib)
            .arg("-d")
            .arg(&def_path)
            .status()
            .map_err(|e| format!("run {}: {e}", dlltool.display()))?;
        if !status.success() {
            return Err(format!("dlltool failed for {lib}"));
        }
        generated += 1;
    }

    if generated == 0 {
        return Err("no FFmpeg import libraries found".to_owned());
    }
    // OUT_DIR must come first so `-lavcodec` and friends resolve to the
    // delay-import archives instead of the eager import libraries.
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=dylib=delayimp");
    if !lib_dir.join("libdelayimp.a").is_file() {
        println!(
            "cargo:warning=libdelayimp.a not found in {}; the link needs it on the search path",
            lib_dir.display()
        );
    }
    Ok(())
}

fn find_dlltool() -> Result<PathBuf, String> {
    let candidates: Vec<String> = match env::var("DLLTOOL") {
        Ok(path) if !path.is_empty() => vec![path],
        _ => vec![
            "dlltool".to_owned(),
            "x86_64-w64-mingw32-dlltool".to_owned(),
        ],
    };
    for name in candidates {
        if Command::new(&name)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(PathBuf::from(name));
        }
    }
    Err("dlltool not found on PATH".to_owned())
}

fn identify_dll(dlltool: &Path, import_lib: &Path) -> Result<String, String> {
    let output = Command::new(dlltool)
        .arg("-I")
        .arg(import_lib)
        .output()
        .map_err(|e| format!("run {}: {e}", dlltool.display()))?;
    if !output.status.success() {
        return Err(format!("dlltool -I failed for {}", import_lib.display()));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("dlltool -I printed nothing for {}", import_lib.display()))
}

fn find_dll(ffmpeg_dir: &Path, lib_dir: &Path, name: &str) -> Option<PathBuf> {
    [
        ffmpeg_dir.join("bin"),
        lib_dir.to_path_buf(),
        ffmpeg_dir.to_path_buf(),
    ]
    .into_iter()
    .map(|dir| dir.join(name))
    .find(|path| path.is_file())
}

fn read_u16(bytes: &[u8], at: usize) -> Result<u16, String> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "truncated PE image".to_owned())
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "truncated PE image".to_owned())
}

/// Read the exported symbol names from a PE DLL, in safe Rust.
fn export_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let e_lfanew = read_u32(bytes, 0x3c)? as usize;
    if bytes.get(e_lfanew..e_lfanew + 4) != Some(b"PE\0\0") {
        return Err("not a PE file".to_owned());
    }
    let coff = e_lfanew + 4;
    let section_count = read_u16(bytes, coff + 2)? as usize;
    let optional_size = read_u16(bytes, coff + 16)? as usize;
    let optional = coff + 20;
    let magic = read_u16(bytes, optional)?;
    let data_dir_offset = match magic {
        0x20b => optional + 112, // PE32+
        0x10b => optional + 96,  // PE32
        _ => return Err(format!("unknown PE optional header magic {magic:#x}")),
    };
    let export_rva = read_u32(bytes, data_dir_offset)? as usize;
    if export_rva == 0 {
        return Ok(Vec::new());
    }

    let sections = optional + optional_size;
    let rva_to_offset = |rva: usize| -> Result<usize, String> {
        for i in 0..section_count {
            let section = sections + i * 40;
            let virtual_size = read_u32(bytes, section + 8)? as usize;
            let virtual_address = read_u32(bytes, section + 12)? as usize;
            let raw_size = read_u32(bytes, section + 16)? as usize;
            let raw_offset = read_u32(bytes, section + 20)? as usize;
            let span = virtual_size.max(raw_size);
            if rva >= virtual_address && rva < virtual_address + span {
                return Ok(raw_offset + (rva - virtual_address));
            }
        }
        Err(format!("RVA {rva:#x} is not in any section"))
    };

    let export = rva_to_offset(export_rva)?;
    let name_count = read_u32(bytes, export + 24)? as usize;
    let names_rva = read_u32(bytes, export + 32)? as usize;
    let names_table = rva_to_offset(names_rva)?;

    let mut names = Vec::with_capacity(name_count);
    for i in 0..name_count {
        let name_rva = read_u32(bytes, names_table + i * 4)? as usize;
        let start = rva_to_offset(name_rva)?;
        let rest = bytes
            .get(start..)
            .ok_or_else(|| "export name outside file".to_owned())?;
        let len = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "unterminated export name".to_owned())?;
        let name = std::str::from_utf8(&rest[..len]).map_err(|_| "export name is not UTF-8")?;
        names.push(name.to_owned());
    }
    Ok(names)
}
