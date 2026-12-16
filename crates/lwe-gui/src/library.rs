//! Library browsing and thumbnails.
//!
//! The daemon only exposes library folders over IPC (`LibraryList` /
//! `LibraryScan`), so the GUI walks those folders itself to show a wallpaper
//! grid. Walking and decoding happen on a worker thread; the UI thread only
//! receives finished items and `ColorImage`s and uploads them as textures.
//!
//! PNG/JPEG/WebP decode in-process through the `image` crate. Videos and AVIF
//! stills need `ffmpeg` (ADR-0005/ADR-0006): the worker extracts one frame at
//! [`THUMBNAIL_SIZE`] and decodes the PNG pipe in-process. When `ffmpeg` is
//! missing or a file cannot be decoded, the tile falls back to a labelled
//! placeholder and can still be applied.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

use egui::ColorImage;

/// Longest thumbnail edge, in pixels.
pub const THUMBNAIL_SIZE: u32 = 128;

/// Upper bound on files shown in the grid, so a folder with thousands of
/// wallpapers does not stall startup or the frame rate.
pub const MAX_ITEMS: usize = 400;

/// Deepest folder nesting walked under a library root.
const MAX_DEPTH: usize = 4;

/// What kind of wallpaper a file is, decided by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

impl MediaKind {
    /// Classify a path; `None` when the extension is not a supported media
    /// type. Mirrors `lwe-media`'s supported formats.
    pub fn of_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "avif" => Some(Self::Image),
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Some(Self::Video),
            _ => None,
        }
    }

    /// Short label shown on placeholder tiles.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Image => "IMAGE",
            Self::Video => "VIDEO",
        }
    }
}

/// One wallpaper file found in the library.
#[derive(Debug, Clone)]
pub struct MediaItem {
    pub path: PathBuf,
    pub kind: MediaKind,
    /// File name shown under the tile.
    pub name: String,
}

/// Messages from the scan worker.
pub enum ScanEvent {
    /// Every file found, sent once before thumbnails.
    Items(Vec<MediaItem>),
    /// A decoded thumbnail for one of the items.
    Thumbnail { path: PathBuf, image: ColorImage },
    /// The walk finished; `errors` lists folders that could not be read.
    Done { errors: Vec<String> },
}

/// A running scan. Dropping it cancels the worker.
pub struct ScanHandle {
    pub events: Receiver<ScanEvent>,
    cancel: Arc<AtomicBool>,
}

impl Drop for ScanHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Start walking `folders` on a worker thread.
///
/// `skip` holds paths that already have a texture, so a rescan does not
/// decode the same image twice.
pub fn spawn_scan(folders: Vec<PathBuf>, skip: HashSet<PathBuf>) -> ScanHandle {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);

    let spawned = std::thread::Builder::new()
        .name("lwe-gui-scan".to_owned())
        .spawn(move || {
            let mut items = Vec::new();
            let mut errors = Vec::new();
            for folder in &folders {
                if worker_cancel.load(Ordering::Relaxed) {
                    return;
                }
                collect_folder(folder, 0, &mut items, &mut errors);
            }
            items.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            });
            items.truncate(MAX_ITEMS);
            if tx.send(ScanEvent::Items(items.clone())).is_err() {
                return;
            }
            for item in &items {
                if worker_cancel.load(Ordering::Relaxed) {
                    return;
                }
                if skip.contains(&item.path) {
                    continue;
                }
                if let Some(image) = decode_thumbnail(item) {
                    let event = ScanEvent::Thumbnail {
                        path: item.path.clone(),
                        image,
                    };
                    if tx.send(event).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(ScanEvent::Done { errors });
        });

    if let Err(error) = spawned {
        // Report the failure through the normal event stream so the UI shows
        // it like any other scan error.
        let (error_tx, error_rx) = mpsc::channel();
        let _ = error_tx.send(ScanEvent::Done {
            errors: vec![format!("cannot start the library scanner: {error}")],
        });
        drop(error_tx);
        return ScanHandle {
            events: error_rx,
            cancel,
        };
    }

    ScanHandle { events: rx, cancel }
}

/// Recursively add supported files under `folder` to `items`.
fn collect_folder(
    folder: &Path,
    depth: usize,
    items: &mut Vec<MediaItem>,
    errors: &mut Vec<String>,
) {
    if items.len() >= MAX_ITEMS {
        return;
    }
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(format!("{}: {error}", folder.display()));
            return;
        }
    };
    for entry in entries {
        if items.len() >= MAX_ITEMS {
            return;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(format!("{}: {error}", folder.display()));
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_dir() {
            if depth < MAX_DEPTH {
                collect_folder(&path, depth + 1, items, errors);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if let Some(kind) = MediaKind::of_path(&path) {
            items.push(MediaItem { path, kind, name });
        }
    }
}

/// Decode `item` and shrink it to at most [`THUMBNAIL_SIZE`] on the long edge.
/// `None` when the file cannot be decoded (corrupt, unsupported, missing
/// `ffmpeg`, or removed while scanning).
fn decode_thumbnail(item: &MediaItem) -> Option<ColorImage> {
    if is_avif(&item.path) {
        // AVIF decodes only through ffmpeg (ADR-0006).
        let bytes = extract_frame_ffmpeg(&item.path, false)?;
        return image_from_bytes(&bytes, THUMBNAIL_SIZE);
    }
    match item.kind {
        MediaKind::Image => {
            let decoded = ::image::ImageReader::open(&item.path)
                .ok()?
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()?;
            image_from_dynamic(decoded, THUMBNAIL_SIZE)
        }
        MediaKind::Video => {
            // Seek a little into the clip for a representative frame; a very
            // short clip can have no frame at 1 s, so retry from the start.
            let bytes = extract_frame_ffmpeg(&item.path, true)
                .or_else(|| extract_frame_ffmpeg(&item.path, false))?;
            image_from_bytes(&bytes, THUMBNAIL_SIZE)
        }
    }
}

/// Is `path` an AVIF still? Those need the ffmpeg decoder (ADR-0006).
fn is_avif(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("avif"))
}

/// Decode an encoded image (e.g. ffmpeg's PNG pipe) into a thumbnail.
fn image_from_bytes(bytes: &[u8], max_edge: u32) -> Option<ColorImage> {
    let decoded = ::image::load_from_memory(bytes).ok()?;
    image_from_dynamic(decoded, max_edge)
}

/// Shrink a decoded image to at most `max_edge` on its long edge, keeping the
/// aspect ratio, and convert it for egui.
fn image_from_dynamic(decoded: ::image::DynamicImage, max_edge: u32) -> Option<ColorImage> {
    let thumb = decoded.thumbnail(max_edge, max_edge);
    let rgba = thumb.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        rgba.as_raw(),
    ))
}

/// Program used for thumbnails. Matches `lwe-media`'s override so a custom
/// FFmpeg install works for both the daemon and the GUI.
fn ffmpeg_program() -> String {
    std::env::var("LWE_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned())
}

/// Extract one frame as PNG bytes through a local `ffmpeg` process.
///
/// `seek_one_second` seeks to 1 s for videos so the preview is not always the
/// (often black) first frame. AVIF stills pass `false`.
fn extract_frame_ffmpeg(path: &Path, seek_one_second: bool) -> Option<Vec<u8>> {
    let scale = format!(
        "scale={size}:{size}:force_original_aspect_ratio=decrease",
        size = THUMBNAIL_SIZE
    );
    let mut command = Command::new(ffmpeg_program());
    command
        .arg("-v")
        .arg("error")
        .arg("-nostdin")
        .arg("-threads")
        .arg("2");
    if seek_one_second {
        command.arg("-ss").arg("1");
    }
    command
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-an")
        .arg("-vf")
        .arg(&scale)
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Do not flash a console window for every thumbnail.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    Some(output.stdout)
}

/// Probe whether `ffmpeg` can be started; used by tests to skip loudly.
#[cfg(test)]
fn ffmpeg_available() -> bool {
    let ok = Command::new(ffmpeg_program())
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !ok {
        eprintln!("SKIPPED: thumbnail test needs ffmpeg on PATH (or LWE_FFMPEG)");
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_media_by_extension() {
        assert_eq!(
            MediaKind::of_path(Path::new("a.PNG")),
            Some(MediaKind::Image)
        );
        assert_eq!(
            MediaKind::of_path(Path::new("a.jpg")),
            Some(MediaKind::Image)
        );
        assert_eq!(
            MediaKind::of_path(Path::new("a.webp")),
            Some(MediaKind::Image)
        );
        assert_eq!(
            MediaKind::of_path(Path::new("a.avif")),
            Some(MediaKind::Image)
        );
        assert_eq!(
            MediaKind::of_path(Path::new("a.mp4")),
            Some(MediaKind::Video)
        );
        assert_eq!(
            MediaKind::of_path(Path::new("a.mkv")),
            Some(MediaKind::Video)
        );
        assert_eq!(MediaKind::of_path(Path::new("notes.txt")), None);
        assert_eq!(MediaKind::of_path(Path::new("noextension")), None);
    }

    #[test]
    fn scan_finds_supported_files_recursively() {
        let root = std::env::temp_dir().join(format!("lwe-gui-scan-{}", std::process::id()));
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).expect("create temp tree");
        std::fs::write(root.join("a.png"), b"not really a png").expect("write file");
        std::fs::write(nested.join("b.mp4"), b"not really a video").expect("write file");
        std::fs::write(nested.join("notes.txt"), b"ignore me").expect("write file");

        let handle = spawn_scan(vec![root.clone()], HashSet::new());
        let mut items = Vec::new();
        let mut finished = false;
        while let Ok(event) = handle.events.recv() {
            match event {
                ScanEvent::Items(found) => items = found,
                ScanEvent::Thumbnail { .. } => {}
                ScanEvent::Done { errors } => {
                    assert!(errors.is_empty(), "unexpected scan errors: {errors:?}");
                    finished = true;
                    break;
                }
            }
        }
        assert!(finished, "scan must finish");
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["a.png", "b.mp4"]);
        assert_eq!(items[0].kind, MediaKind::Image);
        assert_eq!(items[1].kind, MediaKind::Video);

        let _ = std::fs::remove_dir_all(root);
    }

    fn asset(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/test")
            .join(name)
    }

    #[test]
    fn decodes_png_thumbnail_in_process() {
        let item = MediaItem {
            path: asset("still.png"),
            kind: MediaKind::Image,
            name: "still.png".to_owned(),
        };
        let image = decode_thumbnail(&item).expect("PNG must decode in-process");
        assert!(image.size[0] > 0 && image.size[1] > 0);
        assert!(image.size[0] <= THUMBNAIL_SIZE as usize);
        assert!(image.size[1] <= THUMBNAIL_SIZE as usize);
    }

    #[test]
    fn decodes_video_thumbnail_when_ffmpeg_is_available() {
        if !ffmpeg_available() {
            return;
        }
        let item = MediaItem {
            path: asset("loop-tiny.mp4"),
            kind: MediaKind::Video,
            name: "loop-tiny.mp4".to_owned(),
        };
        let image = decode_thumbnail(&item).expect("ffmpeg must extract a video frame");
        assert!(image.size[0] > 0 && image.size[1] > 0);
        assert!(image.size[0] <= THUMBNAIL_SIZE as usize);
        assert!(image.size[1] <= THUMBNAIL_SIZE as usize);
    }

    #[test]
    fn decodes_avif_thumbnail_when_ffmpeg_is_available() {
        if !ffmpeg_available() {
            return;
        }
        let item = MediaItem {
            path: asset("still.avif"),
            kind: MediaKind::Image,
            name: "still.avif".to_owned(),
        };
        let image = decode_thumbnail(&item).expect("ffmpeg must decode an AVIF still");
        assert!(image.size[0] > 0 && image.size[1] > 0);
        assert!(image.size[0] <= THUMBNAIL_SIZE as usize);
        assert!(image.size[1] <= THUMBNAIL_SIZE as usize);
    }

    #[test]
    fn scan_reports_a_missing_folder() {
        let missing = std::env::temp_dir().join(format!(
            "lwe-gui-missing-{}-{}",
            std::process::id(),
            "folder"
        ));
        let _ = std::fs::remove_dir_all(&missing);
        let handle = spawn_scan(vec![missing], HashSet::new());
        let mut errors = None;
        while let Ok(event) = handle.events.recv() {
            if let ScanEvent::Done { errors: found } = event {
                errors = Some(found);
                break;
            }
        }
        assert!(errors.is_some_and(|found| found.len() == 1));
    }
}
