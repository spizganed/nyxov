//! Bug-report helpers shared by `revry doctor --report` and the app: find
//! the newest clip, and hide the home folder and user name.

use std::path::{Path, PathBuf};

const CLIP_EXTS: [&str; 4] = ["mp4", "mkv", "webm", "mov"];

/// The newest clip under `dir`, `depth` folder levels deep.
pub fn newest_clip(dir: &Path, depth: u8) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        let meta = e.metadata().ok()?;
        let found = if meta.is_dir() && depth > 1 {
            newest_clip(&path, depth - 1)
                .and_then(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        } else if path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| CLIP_EXTS.contains(&x.to_ascii_lowercase().as_str()))
        {
            Some((meta.modified().ok()?, path))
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

/// The home folder and the user name, both from the environment.
pub fn home_and_user() -> (Option<String>, Option<String>) {
    let home = env_nonempty(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let user = env_nonempty(if cfg!(windows) { "USERNAME" } else { "USER" });
    (home, user)
}

pub fn redact(text: &str, (home, user): &(Option<String>, Option<String>)) -> String {
    let ci = cfg!(windows);
    let mut out = text.to_string();
    if let Some(h) = home.as_deref().filter(|h| h.len() > 1) {
        out = replace_matching(&out, h, "~", ci, |_, _| true);
        out = replace_matching(&out, &h.replace('\\', "/"), "~", ci, |_, _| true);
    }
    match user.as_deref().filter(|u| u.len() >= 3) {
        // Only a whole component under `home` or `Users`: `/dev/dri` stays.
        Some(u) => replace_matching(&out, u, "<user>", ci, |before, after| {
            let sep = |c: char| c == '/' || c == '\\';
            let before = before.to_ascii_lowercase();
            (before.ends_with("/home/")
                || before.ends_with("\\users\\")
                || before.ends_with("/users/"))
                && after.chars().next().is_none_or(sep)
        }),
        None => out,
    }
}

/// Replaces `needle` where `keep(text_before, text_after)` holds.
/// ASCII case-insensitive when `ci`.
fn replace_matching(
    text: &str,
    needle: &str,
    with: &str,
    ci: bool,
    keep: impl Fn(&str, &str) -> bool,
) -> String {
    let (hay, pat) = if ci {
        (text.to_ascii_lowercase(), needle.to_ascii_lowercase())
    } else {
        (text.to_string(), needle.to_string())
    };
    let mut out = String::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(i) = hay[from..].find(&pat) {
        let start = from + i;
        let end = start + pat.len();
        if keep(&text[..start], &text[end..]) {
            out.push_str(&text[last..start]);
            out.push_str(with);
            last = end;
            from = end;
        } else {
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[last..]);
    out
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_and_user() {
        let ids = (Some("/home/bob".to_string()), Some("bob".to_string()));
        assert_eq!(
            redact("/home/bob/Videos /mnt/users/bob/x", &ids),
            "~/Videos /mnt/users/<user>/x"
        );
        let dev = (Some("/home/dev".to_string()), Some("dev".to_string()));
        assert_eq!(redact("/dev/dri /home/dev/x", &dev), "/dev/dri ~/x");
        assert_eq!(redact("x", &(None, Some("a".into()))), "x");
    }

    #[test]
    fn redacts_windows_home_case_insensitive() {
        let ids = (Some("C:\\Users\\Bob".to_string()), Some("Bob".to_string()));
        for t in ["C:\\Users\\Bob\\x", "c:\\users\\bob\\x", "C:/Users/Bob/x"] {
            let r = redact(t, &ids);
            if cfg!(windows) {
                assert_eq!(r.to_lowercase().replace('\\', "/"), "~/x", "{t}");
            }
        }
    }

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
