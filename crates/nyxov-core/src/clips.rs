//! The clip folder, shared by the app and `nyxov tui`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// File extensions of the clips that the lists show.
pub const EXTENSIONS: [&str; 4] = ["mkv", "mp4", "webm", "mov"];

/// One clip file. Its name is valid UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipFile {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: SystemTime,
}

/// List the clips in `dir` and in its subfolders one level down (the game
/// folders of `organize_by_game`), newest first. Empty files (a save that
/// is in progress) and hidden files and folders are skipped.
pub fn scan(dir: &Path) -> std::io::Result<Vec<ClipFile>> {
    let mut clips = Vec::new();
    for entry in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if !hidden && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let sub = std::fs::read_dir(entry.path()).into_iter().flatten();
            clips.extend(sub.filter_map(Result::ok).filter_map(|e| clip_of_entry(&e)));
        } else if let Some(clip) = clip_of_entry(&entry) {
            clips.push(clip);
        }
    }
    // Same time: the later name first, so daemon names stay in time order.
    clips.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.path.cmp(&a.path)));
    Ok(clips)
}

/// The newest change time of `dir` and its game subfolders. A new clip in
/// a game folder changes only that folder, so a rescan trigger that
/// watches `dir` alone misses it.
pub fn dir_stamp(dir: &Path) -> Option<SystemTime> {
    let own = std::fs::metadata(dir).and_then(|m| m.modified()).ok()?;
    let subs = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            // The file type comes with the listing; only a folder is stat'ed.
            if !e.file_type().ok()?.is_dir() || e.file_name().to_string_lossy().starts_with('.') {
                return None;
            }
            e.metadata().ok()?.modified().ok()
        });
    subs.chain([own]).max()
}

/// The clip of a directory entry, if it is a clip file.
fn clip_of_entry(entry: &std::fs::DirEntry) -> Option<ClipFile> {
    let path = entry.path();
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(ClipFile {
        bytes: meta.len(),
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        path,
    })
}

/// `m:ss`, or `h:mm:ss` from one hour.
pub fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Decimal size: `812 KB`, `48.2 MB`, `1.30 GB`.
pub fn format_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1e6 {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.2} GB", b / 1e9)
    }
}
