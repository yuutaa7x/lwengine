//! Content packages (`.lwe`, FR-2.5).
//!
//! A package is a zip file with `manifest.toml` at its root plus assets. The
//! manifest names the content kind and the entry file inside the archive.
//!
//! Extraction happens on the loader thread (INV-5), never on the render thread.
//! Every archive path is checked before writing so a package can never place a
//! file outside its own cache directory. Size and entry limits keep a corrupt
//! or hostile archive from exhausting memory or disk.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

/// File extension of a content package.
pub const PACKAGE_EXTENSION: &str = "lwe";

/// Manifest path inside the archive.
pub const MANIFEST_FILE: &str = "manifest.toml";

/// Manifest format version this build understands.
pub const PACKAGE_FORMAT: u32 = 1;

/// Largest manifest accepted, in bytes.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Largest total uncompressed payload accepted, in bytes.
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Largest number of zip entries accepted.
const MAX_ENTRIES: usize = 4096;

/// What the package entry file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    Shader,
    Image,
    Video,
}

/// Parsed `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PackageManifest {
    pub format: u32,
    #[serde(default)]
    pub name: Option<String>,
    pub kind: PackageKind,
    /// Path of the main content file inside the archive (relative, `/`).
    pub entry: String,
}

/// An extracted package. All paths are inside `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPackage {
    pub manifest: PackageManifest,
    /// Absolute path of the main content file.
    pub entry: PathBuf,
    /// Directory the package was extracted to.
    pub root: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("cannot open package `{path}`: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot read package `{path}`: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: zip::result::ZipError,
    },
    #[error("invalid package `{path}`: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error("cannot extract package `{path}`: {source}")]
    Extract {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// True when `path` has the `.lwe` extension (case-insensitive).
pub fn is_package(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(PACKAGE_EXTENSION))
}

/// Extract `archive` under `cache_dir/packages/` and return its entry paths.
///
/// The destination is derived from the archive path, size, and modification
/// time, so editing a package never reuses an old extraction.
pub fn extract(archive: &Path, cache_dir: &Path) -> Result<ExtractedPackage, PackageError> {
    let invalid = |reason: String| PackageError::Invalid {
        path: archive.to_path_buf(),
        reason,
    };
    let file = File::open(archive).map_err(|source| PackageError::Open {
        path: archive.to_path_buf(),
        source,
    })?;
    let mut zip = zip::ZipArchive::new(file).map_err(|source| PackageError::Read {
        path: archive.to_path_buf(),
        source,
    })?;
    if zip.len() > MAX_ENTRIES {
        return Err(invalid(format!(
            "too many files ({} > {MAX_ENTRIES})",
            zip.len()
        )));
    }

    let manifest = read_manifest(&mut zip, archive).map_err(&invalid)?;
    validate_entry_name(&manifest.entry)
        .map_err(|reason| invalid(format!("manifest entry: {reason}")))?;
    if !zip_has_entry(&mut zip, &manifest.entry) {
        return Err(invalid(format!(
            "entry file `{}` is not in the archive",
            manifest.entry
        )));
    }

    let root = cache_dir
        .join("packages")
        .join(package_key(archive, &manifest));
    let temp = root.with_extension(format!("tmp-{}", std::process::id()));
    if temp.exists() {
        std::fs::remove_dir_all(&temp).map_err(|source| PackageError::Extract {
            path: archive.to_path_buf(),
            source,
        })?;
    }
    std::fs::create_dir_all(&temp).map_err(|source| PackageError::Extract {
        path: archive.to_path_buf(),
        source,
    })?;

    let outcome = extract_entries(&mut zip, &temp, archive);
    if let Err(error) = outcome {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(error);
    }
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|source| PackageError::Extract {
            path: archive.to_path_buf(),
            source,
        })?;
    }
    std::fs::rename(&temp, &root).map_err(|source| PackageError::Extract {
        path: archive.to_path_buf(),
        source,
    })?;

    let entry = root.join(manifest.entry.replace('/', std::path::MAIN_SEPARATOR_STR));
    Ok(ExtractedPackage {
        manifest,
        entry,
        root,
    })
}

fn read_manifest(
    zip: &mut zip::ZipArchive<File>,
    archive: &Path,
) -> Result<PackageManifest, String> {
    let mut entry = zip
        .by_name(MANIFEST_FILE)
        .map_err(|_| format!("missing `{MANIFEST_FILE}`"))?;
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "`{MANIFEST_FILE}` is larger than {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let mut text = String::new();
    entry
        .by_ref()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| {
            let _ = archive;
            format!("cannot read `{MANIFEST_FILE}`: {error}")
        })?;
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "`{MANIFEST_FILE}` is larger than {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let manifest: PackageManifest = toml::from_str(&text)
        .map_err(|error| format!("cannot parse `{MANIFEST_FILE}`: {error}"))?;
    if manifest.format != PACKAGE_FORMAT {
        return Err(format!(
            "unsupported package format {}; expected {PACKAGE_FORMAT}",
            manifest.format
        ));
    }
    if manifest.entry.trim().is_empty() {
        return Err("manifest `entry` must not be empty".to_owned());
    }
    Ok(manifest)
}

fn zip_has_entry(zip: &mut zip::ZipArchive<File>, name: &str) -> bool {
    (0..zip.len()).any(|index| {
        zip.by_index(index)
            .map(|entry| entry.name().is_ok_and(|entry_name| entry_name == name) && !entry.is_dir())
            .unwrap_or(false)
    })
}

fn extract_entries(
    zip: &mut zip::ZipArchive<File>,
    root: &Path,
    archive: &Path,
) -> Result<(), PackageError> {
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|source| PackageError::Read {
            path: archive.to_path_buf(),
            source,
        })?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|source| PackageError::Read {
                path: archive.to_path_buf(),
                source,
            })?
            .into_owned();
        let relative = entry.enclosed_name().ok_or_else(|| PackageError::Invalid {
            path: archive.to_path_buf(),
            reason: format!("unsafe path `{name}` in archive"),
        })?;
        validate_entry_name(&name).map_err(|reason| PackageError::Invalid {
            path: archive.to_path_buf(),
            reason,
        })?;
        let size = entry.size();
        total = total.saturating_add(size);
        if total > MAX_TOTAL_BYTES {
            return Err(PackageError::Invalid {
                path: archive.to_path_buf(),
                reason: format!("uncompressed size exceeds {MAX_TOTAL_BYTES} bytes"),
            });
        }
        let out_path = root.join(&relative);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| PackageError::Extract {
                path: archive.to_path_buf(),
                source,
            })?;
        }
        let mut out = File::create(&out_path).map_err(|source| PackageError::Extract {
            path: archive.to_path_buf(),
            source,
        })?;
        let mut limited = entry.take(MAX_TOTAL_BYTES - (total - size) + 1);
        let copied = io::copy(&mut limited, &mut out).map_err(|source| PackageError::Extract {
            path: archive.to_path_buf(),
            source,
        })?;
        if copied > size {
            return Err(PackageError::Invalid {
                path: archive.to_path_buf(),
                reason: format!("`{name}` is larger than its declared size"),
            });
        }
        out.flush().map_err(|source| PackageError::Extract {
            path: archive.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// Reject absolute paths, `..`, and backslash separators in archive names.
fn validate_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("path must not be empty".to_owned());
    }
    if name.contains('\\') {
        return Err(format!("`{name}` must use `/` separators"));
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(format!("`{name}` must be relative"));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => return Err(format!("`{name}` contains an unsafe path component")),
        }
    }
    Ok(())
}

/// Stable cache key for an archive: path, size, and modification time.
fn package_key(archive: &Path, manifest: &PackageManifest) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(archive.to_string_lossy().as_bytes());
    if let Ok(metadata) = std::fs::metadata(archive) {
        mix(&metadata.len().to_le_bytes());
        if let Ok(modified) = metadata.modified()
            && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            mix(&since.as_nanos().to_le_bytes());
        }
    }
    mix(manifest.name.as_deref().unwrap_or("").as_bytes());
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn temp_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lwe-package-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let file = File::create(path).expect("create zip");
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (name, bytes) in files {
            writer.start_file(*name, options).expect("start file");
            writer.write_all(bytes).expect("write file");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn extracts_manifest_and_assets() {
        let dir = temp_dir("ok");
        let archive = dir.join("demo.lwe");
        write_zip(
            &archive,
            &[
                (
                    "manifest.toml",
                    b"format = 1\nname = \"Demo\"\nkind = \"shader\"\nentry = \"shader.wgsl\"\n",
                ),
                ("shader.wgsl", b"// shader"),
                ("textures/tex.png", b"png"),
            ],
        );
        let cache = dir.join("cache");
        let package = extract(&archive, &cache).expect("must extract");
        assert_eq!(package.manifest.kind, PackageKind::Shader);
        assert_eq!(package.manifest.name.as_deref(), Some("Demo"));
        assert!(package.entry.is_file());
        assert!(package.root.join("textures/tex.png").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_missing_or_bad_manifest() {
        let dir = temp_dir("bad");
        let archive = dir.join("missing.lwe");
        write_zip(&archive, &[("shader.wgsl", b"// shader")]);
        let error = extract(&archive, &dir.join("cache")).expect_err("must fail");
        assert!(error.to_string().contains("manifest.toml"));

        let archive = dir.join("format.lwe");
        write_zip(
            &archive,
            &[
                (
                    "manifest.toml",
                    b"format = 9\nkind = \"shader\"\nentry = \"a.wgsl\"\n",
                ),
                ("a.wgsl", b"// shader"),
            ],
        );
        let error = extract(&archive, &dir.join("cache")).expect_err("must fail");
        assert!(error.to_string().contains("unsupported package format"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_missing_entry_and_unsafe_paths() {
        let dir = temp_dir("paths");
        let archive = dir.join("missing-entry.lwe");
        write_zip(
            &archive,
            &[(
                "manifest.toml",
                b"format = 1\nkind = \"image\"\nentry = \"missing.png\"\n",
            )],
        );
        let error = extract(&archive, &dir.join("cache")).expect_err("must fail");
        assert!(error.to_string().contains("not in the archive"));

        let archive = dir.join("unsafe.lwe");
        write_zip(
            &archive,
            &[(
                "manifest.toml",
                b"format = 1\nkind = \"shader\"\nentry = \"../evil.wgsl\"\n",
            )],
        );
        let error = extract(&archive, &dir.join("cache")).expect_err("must fail");
        assert!(error.to_string().contains("unsafe path"));

        assert!(validate_entry_name("/absolute").is_err());
        assert!(validate_entry_name("a/../b").is_err());
        assert!(validate_entry_name("a\\b").is_err());
        assert!(validate_entry_name("a/b.wgsl").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_package_extension_case_insensitively() {
        assert!(is_package(Path::new("wall.lwe")));
        assert!(is_package(Path::new("WALL.LWE")));
        assert!(!is_package(Path::new("wall.png")));
        assert!(!is_package(Path::new("lwe")));
    }
}
