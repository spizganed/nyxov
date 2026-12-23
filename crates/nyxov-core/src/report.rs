//! Bug-report helpers shared by `nyxov doctor --report` and the app: find
//! the newest clip.

use std::path::{Path, PathBuf};

const CLIP_EXTS: [&str; 4] = ["mp4", "mkv", "webm", "mov"];

/// The newest clip under `dir`, `depth` folder levels deep.
pub fn newest_clip(dir: &Path, depth: u8) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        // A file can go away meanwhile.
        let Ok(meta) = e.metadata() else {
            continue;
        };
        let found = if meta.is_dir() && depth > 1 {
            newest_clip(&path, depth - 1)
                .and_then(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        } else if path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| CLIP_EXTS.contains(&x.to_ascii_lowercase().as_str()))
        {
            meta.modified().ok().map(|t| (t, path))
        } else {
            None
        };
        if let Some(f) = found
            && best.as_ref().is_none_or(|b| f.0 > b.0)
        {
            best = Some(f);
        }
    }
    best.map(|b| b.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_clip_picks_latest_video() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.mp4"), b"1").unwrap();
        std::fs::write(dir.path().join("note.txt"), b"1").unwrap();
        std::fs::create_dir(dir.path().join("Game")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(dir.path().join("Game/b.mkv"), b"1").unwrap();
        assert_eq!(
            newest_clip(dir.path(), 2).unwrap(),
            dir.path().join("Game/b.mkv")
        );
    }
}
