//! Library browsing and thumbnails.
//!
//! The daemon only exposes library folders over IPC (`LibraryList` /
//! `LibraryScan`), so the GUI walks those folders itself to show a wallpaper
//! grid. Walking and decoding happen on a worker thread; the UI thread only
//! receives finished items and `ColorImage`s and uploads them as textures.
//!
//! Thumbnails go through `lwe-media`'s thumbnail decoder. With the
//! `video-ffmpeg` feature every format (including video and AVIF) decodes
//! in-process; without it, videos and AVIF use the external `ffmpeg` binary
//! (ADR-0005/ADR-0006). When a file cannot be decoded, the tile falls back to
//! a labelled placeholder and can still be applied.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

use egui::ColorImage;

/// Longest thumbnail edge, in pixels.
pub const THUMBNAIL_SIZE: u32 = 96;

/// Upper bound on files shown in the grid, so a folder with thousands of
/// wallpapers does not stall startup or the frame rate.
pub const MAX_ITEMS: usize = 200;

/// Deepest folder nesting walked under a library root.
const MAX_DEPTH: usize = 4;

/// What kind of wallpaper a file is, decided by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    /// `.lwe` content package (FR-2.5).
    Package,
}

impl MediaKind {
    /// Classify a path; `None` when the extension is not a supported media
    /// type. Mirrors `lwe-media`'s supported formats.
    pub fn of_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "avif" => Some(Self::Image),
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Some(Self::Video),
            "lwe" => Some(Self::Package),
            _ => None,
        }
    }

    /// Short label shown on placeholder tiles.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Image => "IMAGE",
            Self::Video => "VIDEO",
            Self::Package => "PACKAGE",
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
    /// Source frame size for videos, probed during the scan.
    pub resolution: Option<(u32, u32)>,
}

/// Messages from the scan worker.
pub enum ScanEvent {
    /// Every file found, sent once before thumbnails.
    Items(Vec<MediaItem>),
    /// A decoded thumbnail for one of the items.
    Thumbnail {
        path: PathBuf,
        image: ColorImage,
        /// Perceptual hash for videos, used to group duplicate clips.
        hash: Option<u64>,
    },
    /// Source dimensions for a video item, probed on the scan worker.
    Resolution {
        path: PathBuf,
        resolution: Option<(u32, u32)>,
    },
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
                if item.kind == MediaKind::Video
                    && let Ok(info) =
                        lwe_media::video::probe(&item.path, 0, lwe_media::video::HwAccel::Off)
                    && tx
                        .send(ScanEvent::Resolution {
                            path: item.path.clone(),
                            resolution: Some(info.source),
                        })
                        .is_err()
                {
                    return;
                }
                if skip.contains(&item.path) {
                    continue;
                }
                if let Some(image) = decode_thumbnail(item) {
                    let hash = (item.kind == MediaKind::Video).then(|| perceptual_hash(&image));
                    let event = ScanEvent::Thumbnail {
                        path: item.path.clone(),
                        image,
                        hash,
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
            items.push(MediaItem {
                path,
                kind,
                name,
                resolution: None,
            });
        }
    }
}

/// Decode `item` and shrink it to at most [`THUMBNAIL_SIZE`] on the long edge.
/// `None` when the file cannot be decoded (corrupt, unsupported, missing
/// decoder, or removed while scanning).
fn decode_thumbnail(item: &MediaItem) -> Option<ColorImage> {
    let frame = lwe_media::thumbnail::load_thumbnail(&item.path, THUMBNAIL_SIZE).ok()?;
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [frame.width as usize, frame.height as usize],
        &frame.rgba,
    ))
}

/// Maximum dHash Hamming distance treated as the same video frame.
const DUPLICATE_HASH_DISTANCE: u32 = 4;

/// Normalize a video file name so resolution/transcode derivatives group
/// together (for example `clip-1080p.mp4` and `clip-720p.mp4`).
pub fn normalized_title(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let mut stem = lower
        .rsplit_once('.')
        .map_or(lower.clone(), |(stem, _)| stem.to_owned());
    for marker in ["-ezgif.com", "ezgif.com", "-video-speed", "-resized"] {
        if let Some(position) = stem.find(marker) {
            stem.truncate(position);
            break;
        }
    }
    let tokens: Vec<&str> = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty() && !is_resolution_token(token))
        .collect();
    if tokens.is_empty() {
        stem
    } else {
        tokens.join("-")
    }
}

fn is_resolution_token(token: &str) -> bool {
    if matches!(
        token,
        "2k" | "4k"
            | "8k"
            | "uhd"
            | "fhd"
            | "hd"
            | "sd"
            | "copy"
            | "resized"
            | "resize"
            | "compressed"
    ) {
        return true;
    }
    if let Some(fps) = token.strip_suffix("fps")
        && !fps.is_empty()
        && fps.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some((width, height)) = token.split_once('x')
        && width.len() >= 3
        && height.len() >= 3
        && width.bytes().all(|b| b.is_ascii_digit())
        && height.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some((width, rest)) = token.split_once('p')
        && width.len() >= 3
        && width.bytes().all(|b| b.is_ascii_digit())
    {
        if rest.is_empty() {
            return true;
        }
        let fps = rest.strip_suffix("fps").unwrap_or(rest);
        return !fps.is_empty() && fps.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Compute a 64-bit difference hash from a decoded thumbnail. Different
/// resolutions of the same clip produce nearly identical hashes.
fn perceptual_hash(image: &ColorImage) -> u64 {
    let width = image.size[0].max(1);
    let height = image.size[1].max(1);
    let luma = |cell_x: usize, cell_y: usize| -> u64 {
        let x0 = (cell_x * width) / 9;
        let x1 = (((cell_x + 1) * width) / 9).max(x0 + 1).min(width);
        let y0 = (cell_y * height) / 8;
        let y1 = (((cell_y + 1) * height) / 8).max(y0 + 1).min(height);
        let mut total = 0u64;
        let mut count = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = image.pixels[y * width + x];
                total += 299 * u64::from(pixel.r())
                    + 587 * u64::from(pixel.g())
                    + 114 * u64::from(pixel.b());
                count += 1;
            }
        }
        total.checked_div(count).unwrap_or(0)
    };

    let mut hash = 0u64;
    let mut bit = 0u32;
    for y in 0..8 {
        for x in 0..8 {
            if luma(x, y) > luma(x + 1, y) {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

/// Group videos that share a normalized title or a near-identical preview
/// hash. Each group is sorted from smaller to larger resolution, and only
/// groups with at least two videos are returned.
pub fn duplicate_groups(items: &[MediaItem], hashes: &HashMap<PathBuf, u64>) -> Vec<Vec<usize>> {
    let videos: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == MediaKind::Video)
        .map(|(index, _)| index)
        .collect();
    let mut parent: Vec<usize> = (0..videos.len()).collect();
    fn find(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        index
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let root_a = find(parent, a);
        let root_b = find(parent, b);
        if root_a != root_b {
            parent[root_b] = root_a;
        }
    }

    let titles: Vec<String> = videos
        .iter()
        .map(|index| normalized_title(&items[*index].name))
        .collect();
    for left in 0..videos.len() {
        for right in (left + 1)..videos.len() {
            let same_title = titles[left] == titles[right];
            let same_hash = match (
                hashes.get(&items[videos[left]].path),
                hashes.get(&items[videos[right]].path),
            ) {
                (Some(a), Some(b)) => (a ^ b).count_ones() <= DUPLICATE_HASH_DISTANCE,
                _ => false,
            };
            if same_title || same_hash {
                union(&mut parent, left, right);
            }
        }
    }

    let mut by_root: HashMap<usize, Vec<usize>> = HashMap::new();
    for (video_index, item_index) in videos.iter().enumerate() {
        let root = find(&mut parent, video_index);
        by_root.entry(root).or_default().push(*item_index);
    }
    let pixels = |item: &MediaItem| -> u64 {
        item.resolution
            .map(|(w, h)| u64::from(w) * u64::from(h))
            .unwrap_or(0)
    };
    let mut groups: Vec<Vec<usize>> = by_root
        .into_values()
        .filter(|group| group.len() >= 2)
        .collect();
    for group in &mut groups {
        group.sort_by(|&a, &b| {
            pixels(&items[a]).cmp(&pixels(&items[b])).then_with(|| {
                items[a]
                    .name
                    .to_ascii_lowercase()
                    .cmp(&items[b].name.to_ascii_lowercase())
            })
        });
    }
    groups.sort_by(|a, b| {
        items[a[0]]
            .name
            .to_ascii_lowercase()
            .cmp(&items[b[0]].name.to_ascii_lowercase())
    });
    groups
}

/// Messages from the background compress/resize worker.
pub enum CompressEvent {
    Done {
        output: PathBuf,
        width: u32,
        height: u32,
    },
    Failed(String),
}

/// A running compress job. Dropping it cancels the ffmpeg child.
pub struct CompressHandle {
    pub events: Receiver<CompressEvent>,
    cancel: Arc<AtomicBool>,
}

impl Drop for CompressHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Compress `input` with H.264 and resize it to `width`x`height`. The frame
/// is scaled to cover the target and center-cropped, so a different aspect
/// ratio (for example 16:9 to 16:10) has no black bars.
pub fn spawn_compress(input: PathBuf, width: u32, height: u32) -> CompressHandle {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let spawned = std::thread::Builder::new()
        .name("lwe-gui-compress".to_owned())
        .spawn(move || {
            let event = compress_video(&input, width, height, &worker_cancel);
            let _ = tx.send(event);
        });
    if spawned.is_err() {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(CompressEvent::Failed(
            "cannot start the video compressor".to_owned(),
        ));
        return CompressHandle { events: rx, cancel };
    }
    CompressHandle { events: rx, cancel }
}

fn compress_video(input: &Path, width: u32, height: u32, cancel: &AtomicBool) -> CompressEvent {
    let width = (width & !1).max(2);
    let height = (height & !1).max(2);
    let output = unique_output_path(input, width, height);
    let program = std::env::var("LWE_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned());
    let filter = compress_filter(width, height);
    let mut command = Command::new(program);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-vf", &filter])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "medium",
            "-crf",
            "23",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-an",
        ])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return CompressEvent::Failed(format!(
                "cannot start ffmpeg: {error} (install FFmpeg or set LWE_FFMPEG)"
            ));
        }
    };

    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&output);
            return CompressEvent::Failed("compression cancelled".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&output);
                return CompressEvent::Failed(format!("ffmpeg failed: {error}"));
            }
        }
    };
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        use std::io::Read;
        let _ = pipe.read_to_string(&mut stderr);
    }
    if !status.success() {
        let _ = std::fs::remove_file(&output);
        return CompressEvent::Failed(format!("ffmpeg failed ({}): {}", status, stderr.trim()));
    }
    CompressEvent::Done {
        output,
        width,
        height,
    }
}

fn compress_filter(width: u32, height: u32) -> String {
    format!("scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}")
}

fn unique_output_path(input: &Path, width: u32, height: u32) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("wallpaper");
    let base = format!("{stem}-{width}x{height}");
    let mut candidate = parent.join(format!("{base}.mp4"));
    let mut suffix = 2u32;
    while candidate.exists() {
        candidate = parent.join(format!("{base}-{suffix}.mp4"));
        suffix += 1;
    }
    candidate
}

/// Whether videos and AVIF can be decoded in this build. Without the feature
/// that needs `ffmpeg`/`ffprobe` on `PATH`; tests skip loudly otherwise.
#[cfg(test)]
fn decoder_available() -> bool {
    #[cfg(feature = "video-ffmpeg")]
    {
        true
    }
    #[cfg(not(feature = "video-ffmpeg"))]
    {
        use std::process::{Command, Stdio};
        let has = |program: &str| {
            Command::new(program)
                .arg("-version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        let ready = has("ffmpeg") && has("ffprobe");
        if !ready {
            eprintln!("SKIPPED: thumbnail test needs ffmpeg and ffprobe on PATH (or LWE_FFMPEG)");
        }
        ready
    }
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
        assert_eq!(
            MediaKind::of_path(Path::new("a.lwe")),
            Some(MediaKind::Package)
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
                ScanEvent::Resolution { .. } => {}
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
            resolution: None,
        };
        let image = decode_thumbnail(&item).expect("PNG must decode in-process");
        assert!(image.size[0] > 0 && image.size[1] > 0);
        assert!(image.size[0] <= THUMBNAIL_SIZE as usize);
        assert!(image.size[1] <= THUMBNAIL_SIZE as usize);
    }

    #[test]
    fn decodes_video_thumbnail_when_ffmpeg_is_available() {
        if !decoder_available() {
            return;
        }
        let item = MediaItem {
            path: asset("loop-tiny.mp4"),
            kind: MediaKind::Video,
            name: "loop-tiny.mp4".to_owned(),
            resolution: None,
        };
        let image = decode_thumbnail(&item).expect("video must extract a thumbnail");
        assert!(image.size[0] > 0 && image.size[1] > 0);
        assert!(image.size[0] <= THUMBNAIL_SIZE as usize);
        assert!(image.size[1] <= THUMBNAIL_SIZE as usize);
    }

    #[test]
    fn decodes_avif_thumbnail_when_ffmpeg_is_available() {
        if !decoder_available() {
            return;
        }
        let item = MediaItem {
            path: asset("still.avif"),
            kind: MediaKind::Image,
            name: "still.avif".to_owned(),
            resolution: None,
        };
        let image = decode_thumbnail(&item).expect("AVIF must decode a thumbnail");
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
    #[test]
    fn normalizes_duplicate_video_titles() {
        let original = "saber-excalibur-fate-stay-night-moewalls-com.mp4";
        let derivative = "saber-excalibur-fate-stay-night-moewalls-com-ezgif.com-video-speed.mp4";
        assert_eq!(normalized_title(original), normalized_title(derivative));
        assert_eq!(
            normalized_title("clip-1080p.mp4"),
            normalized_title("clip-720p30fps.mp4")
        );
        assert_eq!(
            normalized_title("clip-1920x1080.mp4"),
            normalized_title("clip.mp4")
        );
        assert_ne!(
            normalized_title("rikka-katana-chuunibyou-moewalls-com.mp4"),
            normalized_title("rikka-sleeping-chunibyo-moewalls-com.mp4")
        );
    }

    #[test]
    fn duplicate_groups_order_smaller_resolution_first() {
        let item = |name: &str, resolution| MediaItem {
            path: PathBuf::from(name),
            kind: MediaKind::Video,
            name: name.to_owned(),
            resolution,
        };
        let items = vec![
            item("clip-1080p.mp4", Some((1920, 1080))),
            item("other.mp4", Some((1280, 720))),
            item("clip-720p.mp4", Some((1280, 720))),
        ];
        let groups = duplicate_groups(&items, &HashMap::new());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], vec![2, 0]);
    }

    #[test]
    fn perceptual_hash_matches_identical_frames() {
        let image = ColorImage::from_rgba_unmultiplied([16, 16], &vec![120u8; 16 * 16 * 4]);
        let other = ColorImage::from_rgba_unmultiplied([8, 8], &vec![120u8; 8 * 8 * 4]);
        assert_eq!(perceptual_hash(&image), perceptual_hash(&other));
    }

    #[test]
    fn compress_filter_crops_to_fill_without_black_bars() {
        let filter = compress_filter(1920, 1200);
        assert!(filter.contains("force_original_aspect_ratio=increase"));
        assert!(filter.contains("crop=1920:1200"));
        assert!(!filter.contains("pad="));
    }

    #[test]
    fn output_path_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("lwe-gui-compress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let input = dir.join("clip.mp4");
        let first = unique_output_path(&input, 1920, 1080);
        assert_eq!(
            first.file_name().and_then(|n| n.to_str()),
            Some("clip-1920x1080.mp4")
        );
        std::fs::write(&first, b"x").expect("seed output");
        let second = unique_output_path(&input, 1920, 1080);
        assert_eq!(
            second.file_name().and_then(|n| n.to_str()),
            Some("clip-1920x1080-2.mp4")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
