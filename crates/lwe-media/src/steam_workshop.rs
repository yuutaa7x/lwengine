//! Importer for Wallpaper Engine (Steam Workshop app `431960`) video items.
//!
//! Reads `project.json` from each Workshop item directory and resolves items
//! whose `type` is `"video"` to their underlying video file path. Proprietary
//! `scene.pkg` and `web` items are skipped cleanly.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

/// One resolved video wallpaper from a Wallpaper Engine Workshop folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkshopVideo {
    pub title: String,
    pub video_path: PathBuf,
    pub preview_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ProjectJson {
    #[serde(rename = "type")]
    kind: Option<String>,
    file: Option<String>,
    title: Option<String>,
    preview: Option<String>,
}

fn safe_join(root: &Path, relative: &str) -> Option<PathBuf> {
    let rel = Path::new(relative);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    Some(root.join(rel))
}

/// Parse a single Wallpaper Engine Workshop item directory (`<id>/project.json`).
///
/// Returns `None` when the folder has no valid `project.json`, is not a
/// `"video"` item, or references a missing/unsafe path.
pub fn load_workshop_item(item_dir: &Path) -> Option<WorkshopVideo> {
    let text = std::fs::read_to_string(item_dir.join("project.json")).ok()?;
    let project: ProjectJson = serde_json::from_str(&text).ok()?;
    if !project
        .kind
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("video"))
    {
        return None;
    }
    let file = project.file.as_deref()?;
    let video_path = safe_join(item_dir, file)?;
    if !video_path.is_file() {
        return None;
    }
    let preview_path = project
        .preview
        .as_deref()
        .and_then(|p| safe_join(item_dir, p))
        .filter(|p| p.is_file());
    let title = project
        .title
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            item_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Untitled".to_owned());

    Some(WorkshopVideo {
        title,
        video_path,
        preview_path,
    })
}

/// Scan a Steam Workshop `431960` directory and return all valid video items.
pub fn scan_workshop_videos(workshop_dir: &Path) -> Vec<WorkshopVideo> {
    let Ok(entries) = std::fs::read_dir(workshop_dir) else {
        return Vec::new();
    };
    let mut items: Vec<WorkshopVideo> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|dir| load_workshop_item(&dir))
        .collect();
    items.sort_by(|a, b| a.title.cmp(&b.title));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lwe-workshop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_valid_video_item() {
        let root = temp_dir("valid");
        std::fs::write(root.join("loop.mp4"), b"video").unwrap();
        std::fs::write(root.join("preview.jpg"), b"img").unwrap();
        std::fs::write(
            root.join("project.json"),
            r#"{"type":"video","title":"Neon","file":"loop.mp4","preview":"preview.jpg"}"#,
        )
        .unwrap();

        let item = load_workshop_item(&root).expect("should load video item");
        assert_eq!(item.title, "Neon");
        assert_eq!(item.video_path, root.join("loop.mp4"));
        assert_eq!(item.preview_path, Some(root.join("preview.jpg")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_scene_and_path_traversal() {
        let root = temp_dir("skip");
        let scene = root.join("1");
        std::fs::create_dir_all(&scene).unwrap();
        std::fs::write(
            scene.join("project.json"),
            r#"{"type":"scene","title":"Scene","file":"scene.pkg"}"#,
        )
        .unwrap();

        let escape = root.join("2");
        std::fs::create_dir_all(&escape).unwrap();
        std::fs::write(
            escape.join("project.json"),
            r#"{"type":"video","title":"Bad","file":"../secret.mp4"}"#,
        )
        .unwrap();

        assert!(load_workshop_item(&scene).is_none());
        assert!(load_workshop_item(&escape).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
