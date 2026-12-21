//! Thumbnails and durations. FFmpeg runs on the GPUI background executor,
//! off the UI thread. PNG thumbnails are cached under
//! `$XDG_CACHE_HOME/nyxov/thumbs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::library::{Clip, fnv, path_hash};
use crate::media;
use crate::tokens::size::THUMB_PX;

/// Clips that make thumbnails at the same time: half the cores, 1 to 4.
pub fn workers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4))
}

/// Facts about one clip that need FFmpeg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipMeta {
    pub path: PathBuf,
    pub duration: Option<Duration>,
    /// The `game` tag of the file.
    pub game: Option<String>,
    /// The PNG, or why it could not be made.
    pub thumb: Result<PathBuf, String>,
}

/// Cache folder: `%LOCALAPPDATA%\nyxov\thumbs` on Windows,
/// `$XDG_CACHE_HOME/nyxov/thumbs` (else `$HOME/.cache/nyxov/thumbs`) on Unix.
pub fn cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("nyxov").join("thumbs")
}

/// Cache file of a clip. A changed file (size or time) or a new thumbnail
/// size gets a new name.
pub fn cache_path(dir: &Path, clip: &Clip) -> PathBuf {
    let nanos = clip
        .modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut key = fnv(&clip.bytes.to_le_bytes(), path_hash(&clip.path));
    key = fnv(&nanos.to_le_bytes(), key);
    key = fnv(&THUMB_PX.0.to_le_bytes(), key);
    dir.join(format!("{key:016x}.png"))
}

/// Cache files of the timeline strip of a clip: `strip/<key>_<n>.png`,
/// with the key of `cache_path`.
pub fn strip_paths(dir: &Path, clip: &Clip, count: usize) -> Vec<PathBuf> {
    let one = cache_path(dir, clip);
    let key = one
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    (0..count)
        .map(|n| dir.join("strip").join(format!("{key}_{n:02}.png")))
        .collect()
}

/// Delete cache files of clips that are not in `clips` (deleted or changed
/// files). It blocks and only touches names that start with a 16-digit hex key.
pub fn prune(dir: &Path, clips: &[Clip]) {
    let keep: std::collections::HashSet<String> = clips
        .iter()
        .filter_map(|c| {
            let path = cache_path(dir, c);
            Some(path.file_stem()?.to_string_lossy().into_owned())
        })
        .collect();
    for folder in [dir.to_path_buf(), dir.join("strip")] {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let key = name
                .get(..16)
                .filter(|k| k.bytes().all(|b| b.is_ascii_hexdigit()));
            if key.is_some_and(|k| !keep.contains(k))
                && entry.file_type().is_ok_and(|t| t.is_file())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Read the duration and make (or reuse) the thumbnail. It blocks. The
/// duration sits next to the PNG (`<key>.dur`, microseconds, 0 for none),
/// so a cached clip needs no FFmpeg at all.
pub fn make_meta(dir: &Path, clip: &Clip) -> ClipMeta {
    // Sets FFmpeg's log level before the first probe.
    media::init();
    // The pool thread yields to the game and the UI. Set once per thread.
    thread_local!(static LOW: () = nyxov_core::debug::background_thread());
    LOW.with(|()| ());
    let out = cache_path(dir, clip);
    let dur_file = out.with_extension("dur");
    let game_file = out.with_extension("game");
    let game_cached = std::fs::read_to_string(&game_file).ok();
    let (duration, thumb, opened_game) = if out.exists() {
        let cached = std::fs::read_to_string(&dur_file)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        match cached {
            Some(us) => ((us > 0).then(|| Duration::from_micros(us)), Ok(out), None),
            None => {
                let d = media::probe_duration(&clip.path);
                // A failed probe (file locked for a moment) is tried again next time.
                if let Some(d) = d {
                    let _ = std::fs::write(&dur_file, d.as_micros().to_string());
                }
                (d, Ok(out), None)
            }
        }
    } else {
        // One open gives the thumbnail, the duration and the game tag.
        let t = media::thumbnail(&clip.path, &out, THUMB_PX);
        if t.made.is_ok() {
            let _ = std::fs::write(
                &dur_file,
                t.duration.map_or(0, |d| d.as_micros()).to_string(),
            );
        }
        (
            t.duration,
            t.made.map(|()| out).map_err(|e| e.0),
            Some(t.game),
        )
    };
    // The tag sits next to the PNG too (`<key>.game`, empty for none).
    let game = match (game_cached, opened_game) {
        (Some(g), _) => Some(g).filter(|g| !g.is_empty()),
        (None, opened) => {
            let g = opened.unwrap_or_else(|| media::probe_game(&clip.path));
            let _ = std::fs::write(&game_file, g.as_deref().unwrap_or_default());
            g
        }
    };
    ClipMeta {
        path: clip.path.clone(),
        duration,
        game,
        thumb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn cache_key_changes_with_the_file() {
        let clip = Clip {
            path: "/c/a.mkv".into(),
            title: "a".into(),
            bytes: 10,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(5),
        };
        let dir = Path::new("/cache");
        let a = cache_path(dir, &clip);
        assert_eq!(a, cache_path(dir, &clip));
        let bigger = Clip {
            bytes: 11,
            ..clip.clone()
        };
        assert_ne!(a, cache_path(dir, &bigger));
        let newer = Clip {
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(6),
            ..clip
        };
        assert_ne!(a, cache_path(dir, &newer));
        let strip = strip_paths(dir, &bigger, 3);
        assert_eq!(strip.len(), 3);
        assert!(strip[2].starts_with("/cache/strip"));
        assert!(strip[2].to_string_lossy().ends_with("_02.png"));
    }

    #[test]
    fn prune_keeps_live_entries_only() {
        let clip = Clip {
            path: "/c/a.mkv".into(),
            title: "a".into(),
            bytes: 10,
            modified: SystemTime::UNIX_EPOCH,
        };
        let dir = std::env::temp_dir().join(format!("nyxov-prune-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("strip")).unwrap();
        let live = cache_path(&dir, &clip);
        let strip = strip_paths(&dir, &clip, 1).remove(0);
        let dead = dir.join("0000000000000000.png");
        let other = dir.join("notes.txt");
        for f in [&live, &strip, &dead, &other] {
            std::fs::write(f, b"x").unwrap();
        }
        prune(&dir, &[clip]);
        assert!(live.exists() && strip.exists() && other.exists());
        assert!(!dead.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
