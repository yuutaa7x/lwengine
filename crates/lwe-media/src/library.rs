//! Library index and folder watcher (FR-1.3).
//!
//! The index is a small JSON document in the cache directory: one entry per
//! supported image or video file, with size and modification time, so a caller
//! can list the library without rescanning every folder on each start.
//!
//! Watching is optional and never fatal. [`LibraryWatcher::start`] returns an
//! error when the OS refuses (missing folder, inotify limit, sandbox), and the
//! caller is expected to keep working with a manual [`build_index`] plus a
//! `warn` log.
//!
//! Rules from `AGENTS.md`: the watcher runs on its own thread (INV-5), checks
//! for cancellation every [`POLL_TICK`] (INV-6), and the cache path is chosen by
//! the caller from `ProjectPaths::cache_dir()` (INV-9). This crate does not
//! depend on `lwe-core`, so the path is a parameter rather than a lookup.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

/// Debounce window mandated by FR-1.3: a burst of filesystem events becomes one
/// [`LibraryEvent::Changed`].
pub const DEBOUNCE: Duration = Duration::from_millis(500);

/// Cancellation granularity of the watcher loop (INV-6 wants ≤ 200 ms).
const POLL_TICK: Duration = Duration::from_millis(100);

/// Video formats the M2 decoder handles (FR-2.2).
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "webm"];

/// File name of the index inside the cache directory.
const INDEX_FILE_NAME: &str = "library.json";

/// Bumped when the on-disk shape changes; older documents are rebuilt.
const INDEX_VERSION: u32 = 2;

/// Guard rails so one huge or deeply nested folder cannot exhaust memory.
const MAX_DEPTH: usize = 16;
const MAX_ENTRIES: usize = 100_000;

/// What a library file can be assigned as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    /// `.lwe` content package (FR-2.5).
    Package,
}

/// One indexed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// Absolute path of the file.
    pub path: PathBuf,
    pub kind: MediaKind,
    /// Size in bytes.
    pub size: u64,
    /// Modification time in seconds since the Unix epoch; `0` when unknown.
    pub modified: u64,
}

/// The scanned state of every library folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryIndex {
    /// Index format version; a mismatch triggers a rebuild.
    pub version: u32,
    /// Folders this index covers, in the order they were scanned.
    pub folders: Vec<PathBuf>,
    /// Supported files, sorted by path.
    pub entries: Vec<IndexEntry>,
    /// Unix seconds when the index was built.
    pub built_at: u64,
}

impl LibraryIndex {
    /// Files of one kind, e.g. all images.
    pub fn entries_of(&self, kind: MediaKind) -> impl Iterator<Item = &IndexEntry> {
        self.entries.iter().filter(move |entry| entry.kind == kind)
    }
}

/// A change the watcher noticed; the caller rebuilds the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryEvent {
    /// At least one watched folder changed. Paths are sorted and de-duplicated
    /// by the debounce, and may include directories and unsupported files.
    Changed { paths: Vec<PathBuf> },
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("cannot watch `{path}`: {reason}")]
    Watch { path: PathBuf, reason: String },
    #[error("no library folder could be watched: {reason}")]
    Unavailable { reason: String },
    #[error("cannot start the library watcher thread: {0}")]
    WatcherThread(String),
    #[error("cannot write the library index `{path}`: {source}")]
    IndexWrite {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot encode the library index: {0}")]
    IndexEncode(serde_json::Error),
}

/// Path of the index file inside `cache_dir`.
pub fn index_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(INDEX_FILE_NAME)
}

/// Classify a path by extension, case-insensitively.
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if crate::image::SUPPORTED_EXTENSIONS.contains(&extension.as_str()) {
        return Some(MediaKind::Image);
    }
    if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        return Some(MediaKind::Video);
    }
    if extension == crate::package::PACKAGE_EXTENSION {
        return Some(MediaKind::Package);
    }
    None
}

/// Scan every folder and build a fresh index (manual scan path).
///
/// Missing or unreadable folders contribute nothing; they are not an error so
/// one disconnected drive cannot stop the rest of the library.
pub fn build_index(folders: &[PathBuf]) -> LibraryIndex {
    let mut entries = Vec::new();
    for folder in folders {
        collect(folder, &mut entries);
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries.dedup_by(|left, right| left.path == right.path);
    LibraryIndex {
        version: INDEX_VERSION,
        folders: folders.to_vec(),
        entries,
        built_at: now_secs(),
    }
}

/// Load the cached index, rebuilding it when the cache is missing, unreadable,
/// corrupt, written by another version, or built for a different folder list.
pub fn load_or_rebuild(path: &Path, folders: &[PathBuf]) -> LibraryIndex {
    let loaded = std::fs::read_to_string(path)
        .map_err(|error| error.to_string())
        .and_then(|text| {
            serde_json::from_str::<LibraryIndex>(&text).map_err(|error| error.to_string())
        });

    match loaded {
        Ok(index) if index.version == INDEX_VERSION && index.folders == folders => index,
        Ok(index) => {
            tracing::info!(
                path = %path.display(),
                version = index.version,
                "library index is stale; rebuilding"
            );
            build_index(folders)
        }
        Err(reason) => {
            if path.exists() {
                tracing::warn!(
                    path = %path.display(),
                    %reason,
                    "library index unreadable; rebuilding"
                );
            }
            build_index(folders)
        }
    }
}

/// Persist `index`, creating the cache directory and replacing atomically.
pub fn save(index: &LibraryIndex, path: &Path) -> Result<(), LibraryError> {
    let text = serde_json::to_string_pretty(index).map_err(LibraryError::IndexEncode)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| LibraryError::IndexWrite {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text).map_err(|source| LibraryError::IndexWrite {
        path: temp.clone(),
        source,
    })?;
    // Replacing an existing file is not atomic on Windows.
    if path.exists() {
        std::fs::remove_file(path).map_err(|source| LibraryError::IndexWrite {
            path: path.to_path_buf(),
            source,
        })?;
    }
    std::fs::rename(&temp, path).map_err(|source| LibraryError::IndexWrite {
        path: path.to_path_buf(),
        source,
    })
}

/// Watches library folders and emits one debounced event per burst.
///
/// Dropping the value stops the thread; [`LibraryWatcher::stop`] does the same
/// and waits for the join.
#[derive(Debug)]
pub struct LibraryWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LibraryWatcher {
    /// Start watching `folders` recursively, reporting to `events`.
    ///
    /// Returns an error when the OS refuses to watch at all; individual folders
    /// that cannot be watched are logged and skipped.
    pub fn start(
        folders: Vec<PathBuf>,
        events: Sender<LibraryEvent>,
    ) -> Result<Self, LibraryError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("lwe-library-watch".to_owned())
            .spawn(move || run_watcher(folders, events, thread_stop, ready_tx))
            .map_err(|error| LibraryError::WatcherThread(error.to_string()))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(reason)) => {
                let _ = thread.join();
                Err(LibraryError::Unavailable { reason })
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                let _ = thread.join();
                Err(LibraryError::WatcherThread(
                    "the watcher did not become ready in time".to_owned(),
                ))
            }
        }
    }

    /// Stop watching and wait for the thread (bounded by [`POLL_TICK`]).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for LibraryWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

type Ready = Sender<Result<(), String>>;

fn run_watcher(
    folders: Vec<PathBuf>,
    events: Sender<LibraryEvent>,
    stop: Arc<AtomicBool>,
    ready: Ready,
) {
    // The raw channel keeps the notify callback free of debounce work.
    let (raw_tx, raw_rx) = mpsc::channel();
    let mut watcher = match notify::recommended_watcher(move |result| {
        let _ = raw_tx.send(result);
    }) {
        Ok(watcher) => watcher,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };

    let mut watched = 0usize;
    for folder in &folders {
        match watcher.watch(folder, RecursiveMode::Recursive) {
            Ok(()) => watched += 1,
            Err(error) => tracing::warn!(
                folder = %folder.display(),
                %error,
                "cannot watch library folder"
            ),
        }
    }
    if watched == 0 {
        let reason = if folders.is_empty() {
            "no library folders are configured".to_owned()
        } else {
            "none of the library folders could be watched".to_owned()
        };
        let _ = ready.send(Err(reason));
        return;
    }
    if ready.send(Ok(())).is_err() {
        return;
    }
    tracing::debug!(folders = watched, "library watcher started");

    let mut pending: BTreeSet<PathBuf> = BTreeSet::new();
    let mut deadline: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let wait = deadline.map_or(POLL_TICK, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .min(POLL_TICK)
        });
        match raw_rx.recv_timeout(wait) {
            Ok(Ok(event)) => {
                pending.extend(event.paths);
                deadline = Some(Instant::now() + DEBOUNCE);
            }
            Ok(Err(error)) => tracing::warn!(%error, "filesystem watcher error"),
            Err(RecvTimeoutError::Timeout) => {
                let due = deadline.is_some_and(|deadline| Instant::now() >= deadline);
                if due && !pending.is_empty() {
                    let paths: Vec<PathBuf> = std::mem::take(&mut pending).into_iter().collect();
                    deadline = None;
                    if events.send(LibraryEvent::Changed { paths }).is_err() {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    tracing::debug!("library watcher stopped");
}

fn collect(root: &Path, out: &mut Vec<IndexEntry>) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                tracing::warn!(
                    root = %root.display(),
                    limit = MAX_ENTRIES,
                    "library index truncated"
                );
                return;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            let path = entry.path();
            let Some(kind) = media_kind(&path) else {
                continue;
            };
            // `PathBuf` does not round-trip through JSON when it is not UTF-8.
            if path.to_str().is_none() {
                tracing::debug!(path = %path.display(), "skipping a non-UTF-8 path");
                continue;
            }
            let (size, modified) = match entry.metadata() {
                Ok(metadata) => (
                    metadata.len(),
                    metadata.modified().ok().and_then(epoch_secs).unwrap_or(0),
                ),
                Err(_) => (0, 0),
            };
            out.push(IndexEntry {
                path,
                kind,
                size,
                modified,
            });
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn epoch_secs(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lwe-library-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("must create the temp dir");
        dir
    }

    fn sample_library(dir: &Path) -> PathBuf {
        let folder = dir.join("wallpapers");
        fs::create_dir_all(folder.join("nested")).expect("must create the folder");
        fs::write(folder.join("still.png"), b"png").expect("must write");
        fs::write(folder.join("nested/motion.mp4"), b"mp4!").expect("must write");
        fs::write(folder.join("notes.txt"), b"notes").expect("must write");
        folder
    }

    #[test]
    fn index_lists_only_supported_files() {
        let dir = temp_dir("index");
        let folder = sample_library(&dir);
        let index = build_index(std::slice::from_ref(&folder));
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.entries_of(MediaKind::Image).count(), 1);
        assert_eq!(index.entries_of(MediaKind::Video).count(), 1);
        assert_eq!(index.version, INDEX_VERSION);
        assert_eq!(index.folders, vec![folder.clone()]);

        let image = index
            .entries_of(MediaKind::Image)
            .next()
            .expect("one image");
        assert_eq!(image.size, 3);
        assert!(image.path.ends_with("still.png"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_roundtrips_through_the_cache_file() {
        let dir = temp_dir("roundtrip");
        let folder = sample_library(&dir);
        let cache = index_path(&dir.join("cache"));

        let built = build_index(std::slice::from_ref(&folder));
        save(&built, &cache).expect("must save");

        let loaded = load_or_rebuild(&cache, std::slice::from_ref(&folder));
        assert_eq!(loaded, built);
        assert_eq!(loaded.entries, built.entries);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_cache_is_rebuilt_without_panicking() {
        let dir = temp_dir("corrupt");
        let folder = sample_library(&dir);
        let cache = dir.join("library.json");
        fs::write(&cache, b"{ this is not json").expect("must write corrupt index");

        let index = load_or_rebuild(&cache, std::slice::from_ref(&folder));
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.folders, vec![folder.clone()]);

        // The rebuild must be saveable over the corrupt file.
        save(&index, &cache).expect("must overwrite");
        assert!(
            load_or_rebuild(&cache, std::slice::from_ref(&folder))
                .entries
                .len()
                == 2
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_cache_is_built_from_scratch() {
        let dir = temp_dir("missing");
        let folder = sample_library(&dir);
        let cache = index_path(&dir.join("cache"));
        assert!(!cache.exists());

        let index = load_or_rebuild(&cache, std::slice::from_ref(&folder));
        assert_eq!(index.entries.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_folder_list_forces_a_rebuild() {
        let dir = temp_dir("folders");
        let folder = sample_library(&dir);
        let cache = index_path(&dir.join("cache"));
        save(&build_index(std::slice::from_ref(&folder)), &cache).expect("must save");

        let other = dir.join("other");
        fs::create_dir_all(&other).expect("must create");
        let index = load_or_rebuild(&cache, &[folder.clone(), other.clone()]);
        assert_eq!(index.folders, vec![folder, other]);
        assert_eq!(index.entries.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_kind_is_case_insensitive() {
        assert_eq!(media_kind(Path::new("A.PNG")), Some(MediaKind::Image));
        assert_eq!(media_kind(Path::new("a.JpEg")), Some(MediaKind::Image));
        assert_eq!(media_kind(Path::new("a.WEBM")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("a.lwe")), Some(MediaKind::Package));
        assert_eq!(media_kind(Path::new("a.LWE")), Some(MediaKind::Package));
        assert_eq!(media_kind(Path::new("a.txt")), None);
        assert_eq!(media_kind(Path::new("no-extension")), None);
    }

    #[test]
    fn new_file_emits_one_debounced_event() {
        let dir = temp_dir("watch");
        let (events, received) = mpsc::channel();
        let watcher = LibraryWatcher::start(vec![dir.clone()], events).expect("watch must start");
        std::thread::sleep(Duration::from_millis(200));

        fs::write(dir.join("new.png"), b"new").expect("must write");

        match received
            .recv_timeout(Duration::from_secs(10))
            .expect("an event after the debounce window")
        {
            LibraryEvent::Changed { paths } => assert!(
                paths.iter().any(|path| path.ends_with("new.png")),
                "unexpected paths: {paths:?}"
            ),
        }
        // The burst is collapsed: one write must not produce a second event.
        assert!(
            received.recv_timeout(Duration::from_millis(1500)).is_err(),
            "expected exactly one debounced event"
        );

        watcher.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_returns_promptly() {
        let dir = temp_dir("watch-stop");
        let (events, _received) = mpsc::channel();
        let watcher = LibraryWatcher::start(vec![dir.clone()], events).expect("watch must start");
        let started = Instant::now();
        watcher.stop();
        // INV-6 asks for 200 ms; the loop wakes every `POLL_TICK` (100 ms), so
        // this covers one tick plus thread wakeup slack.
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "stop must not block for {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwatchable_folders_are_an_error_not_a_panic() {
        let dir = temp_dir("watch-missing");
        let (events, _received) = mpsc::channel();
        let error = LibraryWatcher::start(vec![dir.join("gone")], events)
            .expect_err("a missing folder cannot be watched");
        assert!(
            matches!(error, LibraryError::Unavailable { .. }),
            "unexpected error: {error}"
        );

        let (events, _received) = mpsc::channel();
        let error = LibraryWatcher::start(Vec::new(), events).expect_err("nothing to watch");
        assert!(
            matches!(error, LibraryError::Unavailable { .. }),
            "unexpected error: {error}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
