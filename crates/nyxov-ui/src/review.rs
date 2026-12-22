//! Review mode: which clips are new (pure). `ui.toml` keeps one [`Reviewed`]
//! per clip folder. Without it no clip is new; the clips do not change.

use std::collections::BTreeSet;
use std::time::SystemTime;

use nyxov_core::config::is_clip_name;
use serde::{Deserialize, Serialize};

use crate::library::Clip;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewed {
    /// Clips older than this are reviewed (unix seconds).
    since: u64,
    /// File names of the later clips that the user decided on.
    done: BTreeSet<String>,
}

impl Reviewed {
    /// All clips up to `since` count as reviewed.
    pub fn new(since: u64) -> Self {
        Self {
            since,
            done: BTreeSet::new(),
        }
    }

    /// Only names that Nyxov gives count: an edit, a shrunk file or a
    /// renamed clip went through the hands of the user.
    pub fn is_new(&self, clip: &Clip) -> bool {
        let name = name(clip);
        secs(clip) >= self.since && !self.done.contains(name) && is_clip_name(name)
    }

    /// The user decided on the clip `name`.
    pub fn decide(&mut self, name: &str) {
        if is_clip_name(name) {
            self.done.insert(name.to_string());
        }
    }

    /// Move `since` up to the oldest new clip and forget the names before
    /// it. A clip time in the future must not hide the clips until then.
    pub fn compact(&mut self, clips: &[Clip], now: u64) {
        let new = clips.iter().filter(|c| self.is_new(c));
        let Some(oldest) = new.map(secs).min() else {
            return;
        };
        self.since = self.since.max(oldest.min(now));
        self.done = clips
            .iter()
            .filter(|c| secs(c) >= self.since)
            .map(name)
            .filter(|n| self.done.contains(*n))
            .map(String::from)
            .collect();
    }
}

fn name(clip: &Clip) -> &str {
    clip.path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// The file time, not the time in the name: that is local time and jumps
/// back in autumn.
fn secs(clip: &Clip) -> u64 {
    clip.modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const A: &str = "Nyxov_2026-12-01_10-00-00.mp4";
    const B: &str = "Nyxov_2026-12-01_10-00-01.mkv";
    const C: &str = "Nyxov_2026-12-01_10-00-01_2.mp4";

    fn clip(name: &str, secs: u64) -> Clip {
        Clip {
            path: std::path::Path::new("/clips").join(name),
            title: String::new(),
            bytes: 1,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
        }
    }

    fn new_names(r: &Reviewed, clips: &[Clip]) -> Vec<String> {
        let new = clips.iter().filter(|c| r.is_new(c));
        new.map(|c| name(c).to_string()).collect()
    }

    #[test]
    fn only_later_undecided_nyxov_clips_are_new() {
        let mut r = Reviewed::new(100);
        let clips = [
            clip(A, 99),
            clip(B, 100),
            clip(C, 200),
            clip("Edit of 2026-12-01.mkv", 200),
            clip("Nyxov_2026-12-01_10-00-00_edit.mp4", 200),
            clip("ace.mp4", 200),
        ];
        assert_eq!(new_names(&r, &clips), [B, C]);
        r.decide(C);
        r.decide("ace.mp4");
        assert_eq!(new_names(&r, &clips), [B]);
        assert_eq!(r.done.len(), 1);
        // A replaced original keeps its name and gets a new time.
        assert!(!r.is_new(&clip(C, 900)));
    }

    #[test]
    fn compact_keeps_what_is_new_and_what_is_decided() {
        let mut r = Reviewed::new(100);
        let clips = [clip(A, 110), clip(B, 120), clip(C, 130)];
        r.decide(A);
        r.decide(C);
        r.compact(&clips, 1000);
        assert_eq!((r.since, r.done.len()), (120, 1));
        assert_eq!(new_names(&r, &clips), [B]);
        // An unmounted folder, or nothing new: no change.
        let before = r.clone();
        r.compact(&[], 1000);
        r.compact(&clips[2..], 1000);
        assert_eq!(r, before);
    }

    #[test]
    fn a_clip_from_the_future_does_not_hide_the_next_ones() {
        let mut r = Reviewed::new(100);
        r.compact(&[clip(A, 9000)], 500);
        assert!(r.is_new(&clip(A, 9000)) && r.is_new(&clip(B, 501)));
        // The clock went back: nothing becomes new again.
        r.compact(&[clip(A, 9000)], 50);
        assert_eq!(r.since, 500);
    }
}
