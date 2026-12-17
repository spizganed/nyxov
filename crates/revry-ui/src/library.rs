//! Clip library: scan the clip folder and format clip details.
//!
//! The daemon writes `Revry_YYYY-MM-DD_HH-MM-SS[_N].<ext>` and Shrink writes
//! `<stem>_<N>mb.mp4`. Save in the editor writes `<stem>_edit[_N].<ext>`.
//! The UI also lists other video files in the folder.
//! Nothing in a clip marks it as a game or a desktop recording, so the
//! library has no Games and Desktop filters.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// File extensions that the library lists.
const EXTENSIONS: [&str; 4] = ["mkv", "mp4", "webm", "mov"];

/// One clip file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub path: PathBuf,
    pub title: String,
    pub bytes: u64,
    pub modified: SystemTime,
}

impl Clip {
    /// Stable identity for element IDs and caches.
    pub fn id(&self) -> u64 {
        path_hash(&self.path)
    }
}

/// FNV-1a hash of a path. Stable across runs (unlike `DefaultHasher`).
pub fn path_hash(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        fnv(path.as_os_str().as_bytes(), 0xcbf2_9ce4_8422_2325)
    }
    #[cfg(not(unix))]
    {
        fnv(path.as_os_str().as_encoded_bytes(), 0xcbf2_9ce4_8422_2325)
    }
}

/// FNV-1a over `bytes`, from `seed`.
pub fn fnv(bytes: &[u8], seed: u64) -> u64 {
    bytes.iter().fold(seed, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Why a scan failed.
#[derive(Debug)]
pub enum ScanError {
    /// The folder does not exist yet. The daemon makes it on the first save.
    Missing(PathBuf),
    Io(PathBuf, std::io::Error),
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(p) => write!(
                f,
                "{}",
                crate::i18n::tf("{0} does not exist", &[&p.display()])
            ),
            Self::Io(p, e) => write!(
                f,
                "{}",
                crate::i18n::tf("cannot read {0}: {1}", &[&p.display(), e])
            ),
        }
    }
}

/// List the clips in `dir` and in its subfolders one level down (the game
/// folders of `organize_by_game`), newest first. Empty files (a save that
/// is in progress) and hidden files and folders are skipped.
pub fn scan(dir: &Path) -> Result<Vec<Clip>, ScanError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ScanError::Missing(dir.to_path_buf()));
        }
        Err(e) => return Err(ScanError::Io(dir.to_path_buf(), e)),
    };
    let mut clips = Vec::new();
    for entry in entries.filter_map(Result::ok) {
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
            let hidden = e.file_name().to_string_lossy().starts_with('.');
            let meta = e.metadata().ok().filter(|m| m.is_dir() && !hidden)?;
            meta.modified().ok()
        });
    subs.chain([own]).max()
}

/// The clip of a directory entry, if it is a clip file.
fn clip_of_entry(entry: &std::fs::DirEntry) -> Option<Clip> {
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
    let stem = path.file_stem()?.to_str()?;
    Some(Clip {
        title: title_for(stem),
        bytes: meta.len(),
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        path,
    })
}

/// The game of a clip in the clip folder `root`: the name of its game
/// subfolder, or `None` for a clip directly in `root`.
pub fn game_of(clip: &Path, root: &Path) -> Option<String> {
    let parent = clip.parent()?;
    (parent != root && parent.parent() == Some(root))
        .then(|| parent.file_name()?.to_str().map(str::to_string))
        .flatten()
}

/// The game folders that hold clips, A to Z.
pub fn games(clips: &[Clip], root: &Path) -> Vec<String> {
    let mut games: Vec<String> = clips
        .iter()
        .filter_map(|c| game_of(&c.path, root))
        .collect();
    games.sort_by_cached_key(|g| (g.to_lowercase(), g.clone()));
    games.dedup();
    games
}

/// How the clip list is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SortKey {
    /// Newest first.
    #[default]
    Date,
    /// A to Z.
    Name,
    /// Largest first.
    Size,
    /// Longest first. A clip with no known length goes last.
    Length,
}

impl SortKey {
    pub const ALL: [Self; 4] = [Self::Date, Self::Name, Self::Size, Self::Length];

    pub fn label(self) -> &'static str {
        match self {
            Self::Date => crate::i18n::t("Date"),
            Self::Name => crate::i18n::t("Name"),
            Self::Size => crate::i18n::t("Size"),
            Self::Length => crate::i18n::t("Length"),
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Date => crate::i18n::t("Newest first"),
            Self::Name => crate::i18n::t("A to Z"),
            Self::Size => crate::i18n::t("Largest first"),
            Self::Length => crate::i18n::t("Longest first"),
        }
    }
}

/// Indices into `clips` (newest first) that match `query`, in the order of
/// `key`. The query is a case-insensitive part of the title.
pub fn arrange(
    clips: &[Clip],
    key: SortKey,
    query: &str,
    duration: impl Fn(&Clip) -> Option<Duration>,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut shown: Vec<usize> = (0..clips.len())
        .filter(|&ix| query.is_empty() || clips[ix].title.to_lowercase().contains(&query))
        .collect();
    // The sort is stable: equal clips keep the newest-first order.
    match key {
        SortKey::Date => {}
        SortKey::Name => shown.sort_by_cached_key(|&ix| clips[ix].title.to_lowercase()),
        SortKey::Size => shown.sort_by_key(|&ix| std::cmp::Reverse(clips[ix].bytes)),
        SortKey::Length => shown.sort_by_key(|&ix| std::cmp::Reverse(duration(&clips[ix]))),
    }
    shown
}

/// The path that a rename of `path` to the file stem `name` makes. The
/// folder and the extension stay. An error says what to change.
pub fn rename_target(path: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::i18n::t("Enter a name.").into());
    }
    // On Windows `\` and `C:` leave the folder and `name:x` writes an
    // alternate data stream.
    let bad: &[char] = if cfg!(windows) {
        &['/', '\\', ':', '\0']
    } else {
        &['/', '\0']
    };
    if name.contains(bad) {
        return Err(crate::i18n::t("A name cannot contain a slash or a colon.").into());
    }
    if name.starts_with('.') {
        return Err(crate::i18n::t("A name cannot start with a dot.").into());
    }
    if cfg!(windows) && windows_forbids(name) {
        return Err(crate::i18n::t("Windows does not allow that name.").into());
    }
    let mut file = name.to_string();
    if let Some(ext) = path.extension() {
        file.push('.');
        file.push_str(&ext.to_string_lossy());
    }
    if file.len() > 255 {
        return Err(crate::i18n::t("That name is too long.").into());
    }
    let target = path.with_file_name(file);
    // On Windows "Clip" names the file "clip": a case-only rename is fine.
    let same_file = || {
        path.canonicalize()
            .is_ok_and(|p| target.canonicalize().is_ok_and(|t| t == p))
    };
    if target != path && target.symlink_metadata().is_ok() && !same_file() {
        return Err(crate::i18n::t("A file with that name exists. Pick another name.").into());
    }
    Ok(target)
}

/// Windows cannot make a file named like a device (`CON`, `com1.mkv`),
/// ending in a dot, or with `< > " | ? *` or a control character.
fn windows_forbids(name: &str) -> bool {
    const DEVICES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    name.ends_with('.')
        || name.contains(|c: char| "<>\"|?*".contains(c) || c < ' ')
        || DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem))
}

/// The display title of a clip file stem. A daemon name becomes
/// "Replay HH:MM:SS"; the date is in the detail line. Other names stay.
pub fn title_for(stem: &str) -> String {
    let Some(rest) = stem.strip_prefix("Revry_") else {
        return stem.to_string();
    };
    // rest: YYYY-MM-DD_HH-MM-SS, then optional `_N`, `_<N>mb` and `_edit`.
    let mut parts = rest.split('_');
    let (Some(date), Some(time)) = (parts.next(), parts.next()) else {
        return stem.to_string();
    };
    let time_ok = time.len() == 8 && time.split('-').all(|t| t.len() == 2);
    if date.len() != 10 || !time_ok {
        return stem.to_string();
    }
    let mut title = crate::i18n::tf("Replay {0}", &[&time.replace('-', ":")]);
    for part in parts {
        if let Some(mb) = part.strip_suffix("mb").filter(|n| n.parse::<u32>().is_ok()) {
            title.push_str(&crate::i18n::tf(", shrunk to {0} MB", &[&mb]));
        } else if part == "edit" {
            title.push_str(crate::i18n::t(", edited"));
        } else if part.parse::<u32>().is_ok() {
            title.push_str(&format!(" ({part})"));
        } else {
            return stem.to_string();
        }
    }
    title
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

/// Timecode with hundredths: `mm:ss.cc`, or `h:mm:ss.cc` from one hour.
pub fn format_timecode(d: Duration) -> String {
    let cs = d.as_millis() / 10;
    let (h, m, s, c) = (cs / 360_000, (cs / 6000) % 60, (cs / 100) % 60, cs % 100);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{c:02}")
    } else {
        format!("{m:02}:{s:02}.{c:02}")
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

/// Local date `YYYY-MM-DD`.
pub fn format_date(t: SystemTime) -> String {
    jiff::Timestamp::try_from(t)
        .map(|ts| {
            ts.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_default()
}

/// The line under a card title: size and date.
pub fn card_detail(clip: &Clip) -> String {
    format!(
        "{}  {}",
        format_size(clip.bytes),
        format_date(clip.modified)
    )
}

/// The local calendar day of `t`.
pub fn local_day(t: SystemTime) -> Date {
    jiff::Timestamp::try_from(t)
        .map(|ts| ts.to_zoned(jiff::tz::TimeZone::system()).date())
        .unwrap_or_default()
}

/// The header of a day: "Today", "Yesterday", else "Monday 9 December
/// 2026".
pub fn day_label(day: Date, today: Date) -> String {
    if day == today {
        crate::i18n::t("Today").into()
    } else if today.yesterday().is_ok_and(|y| y == day) {
        crate::i18n::t("Yesterday").into()
    } else {
        day.strftime("%A %-d %B %Y").to_string()
    }
}

/// A run of clips in the shown list. `label` is the day header, or `None`
/// for the one group of a sort that is not by date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub label: Option<String>,
    pub range: Range<usize>,
}

/// Group a list that is newest first by day. `days[i]` is the day of the
/// clip at `i`. Clips of one day are next to each other.
pub fn day_groups(days: &[Date], today: Date) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (ix, day) in days.iter().enumerate() {
        match groups.last_mut() {
            Some(last) if days[last.range.start] == *day => last.range.end = ix + 1,
            _ => groups.push(Group {
                label: Some(day_label(*day, today)),
                range: ix..ix + 1,
            }),
        }
    }
    groups
}

/// One group with no header, for a sort that is not by date.
pub fn one_group(count: usize) -> Vec<Group> {
    if count == 0 {
        return Vec::new();
    }
    vec![Group {
        label: None,
        range: 0..count,
    }]
}

/// Columns of the clip grid for `avail` pixels: as many cards of at least
/// `min_card` with `gap` between as fit, and at least 1.
pub fn grid_columns(avail: f32, min_card: f32, gap: f32) -> usize {
    (((avail + gap) / (min_card + gap)).floor() as usize).max(1)
}

/// Width of one card when `cols` cards and their gaps fill `avail`.
pub fn card_width(avail: f32, cols: usize, gap: f32) -> f32 {
    let cols = cols.max(1) as f32;
    ((avail - gap * (cols - 1.0)) / cols).max(0.0)
}

/// What the grid draws, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridLine {
    Header(String),
    /// A row of cards: indices into the shown list.
    Row(Range<usize>),
}

/// Lay the groups out in rows of `cols` cards. A header comes before each
/// labelled group, and a row never crosses a group.
pub fn grid_lines(groups: &[Group], cols: usize) -> Vec<GridLine> {
    let cols = cols.max(1);
    let mut lines = Vec::new();
    for group in groups {
        if let Some(label) = &group.label {
            lines.push(GridLine::Header(label.clone()));
        }
        let mut at = group.range.start;
        while at < group.range.end {
            let end = (at + cols).min(group.range.end);
            lines.push(GridLine::Row(at..end));
            at = end;
        }
    }
    lines
}

/// An arrow key in the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

/// The card that `step` reaches from card `from`. `rows` are the card rows
/// of the grid. Left and right walk the whole list, so they pass from the
/// end of a row to the next one. Up and down keep the column, or go to the
/// last card of a shorter row. At an edge the card stays.
pub fn grid_step(rows: &[Range<usize>], from: usize, step: Arrow) -> usize {
    let Some(last) = rows.last().map(|r| r.end.saturating_sub(1)) else {
        return from;
    };
    let row = rows.iter().position(|r| r.contains(&from));
    match (step, row) {
        (Arrow::Left, _) => from.saturating_sub(1),
        (Arrow::Right, _) => (from + 1).min(last),
        (Arrow::Up, Some(r)) if r > 0 => {
            let col = from - rows[r].start;
            let above = &rows[r - 1];
            above.start + col.min(above.len() - 1)
        }
        (Arrow::Down, Some(r)) if r + 1 < rows.len() => {
            let col = from - rows[r].start;
            let below = &rows[r + 1];
            below.start + col.min(below.len() - 1)
        }
        _ => from,
    }
}

/// The mono detail line of a row: duration, size, date.
pub fn detail_line(clip: &Clip, duration: Option<Duration>) -> String {
    let duration = duration.map_or_else(|| "-:--".to_string(), format_duration);
    format!(
        "{duration}  {}  {}",
        format_size(clip.bytes),
        format_date(clip.modified)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_for("Revry_2026-12-09_14-03-22"), "Replay 14:03:22");
        assert_eq!(
            title_for("Revry_2026-12-09_14-03-22_2"),
            "Replay 14:03:22 (2)"
        );
        assert_eq!(
            title_for("Revry_2026-12-09_14-03-22_10mb"),
            "Replay 14:03:22, shrunk to 10 MB"
        );
        assert_eq!(
            title_for("Revry_2026-12-09_14-03-22_edit_2"),
            "Replay 14:03:22, edited (2)"
        );
        assert_eq!(title_for("my boss fight"), "my boss fight");
        assert_eq!(title_for("Revry_notes"), "Revry_notes");
        assert_eq!(
            title_for("Revry_2026-12-09_14-03-22_x"),
            "Revry_2026-12-09_14-03-22_x"
        );
    }

    #[test]
    fn formats() {
        assert_eq!(format_duration(Duration::from_secs(5)), "0:05");
        assert_eq!(format_duration(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(format_timecode(Duration::from_millis(62_345)), "01:02.34");
        assert_eq!(
            format_timecode(Duration::from_millis(3_600_000)),
            "1:00:00.00"
        );
        assert_eq!(format_size(120), "1 KB");
        assert_eq!(format_size(48_210_000), "48.2 MB");
        assert_eq!(format_size(1_300_000_000), "1.30 GB");
    }

    #[test]
    fn scan_lists_videos_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8], age: u64| {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            let t = SystemTime::now() - Duration::from_secs(age);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        write("Revry_2026-12-09_14-03-22.mkv", b"x", 100);
        write("Revry_2026-12-09_14-05-00.mkv", b"x", 10);
        write("other.MP4", b"x", 50);
        write("empty.mkv", b"", 1);
        write(".hidden.mkv", b"x", 1);
        write("notes.txt", b"x", 1);
        let clips = scan(dir.path()).unwrap();
        let titles: Vec<_> = clips.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Replay 14:05:00", "other", "Replay 14:03:22"]);
        assert!(matches!(
            scan(&dir.path().join("nope")),
            Err(ScanError::Missing(_))
        ));
    }

    #[test]
    fn scan_finds_clips_in_game_folders_one_level_down() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (sub, name) in [
            ("", "top.mkv"),
            ("ELDEN RING", "boss.mkv"),
            ("Desktop", "web.mp4"),
            (".hidden", "secret.mkv"),
            ("ELDEN RING/deeper", "nested.mkv"),
        ] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            std::fs::write(root.join(sub).join(name), b"x").unwrap();
        }
        let clips = scan(root).unwrap();
        let mut titles: Vec<_> = clips.iter().map(|c| c.title.as_str()).collect();
        titles.sort();
        assert_eq!(titles, ["boss", "top", "web"]);
        let game = |t: &str| {
            let c = clips.iter().find(|c| c.title == t).unwrap();
            game_of(&c.path, root)
        };
        assert_eq!(game("boss").as_deref(), Some("ELDEN RING"));
        assert_eq!(game("web").as_deref(), Some("Desktop"));
        assert_eq!(game("top"), None);
        assert_eq!(games(&clips, root), ["Desktop", "ELDEN RING"]);
        assert_eq!(game_of(&root.join("a/b/c.mkv"), root), None);
        assert!(dir_stamp(root).is_some() && dir_stamp(&root.join("nope")).is_none());
    }

    fn clip_of(title: &str, bytes: u64, age: u64) -> Clip {
        Clip {
            path: format!("/c/{title}.mkv").into(),
            title: title.into(),
            bytes,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1000 - age),
        }
    }

    #[test]
    fn arrange_sorts_and_filters() {
        let clips = [
            clip_of("Zed", 10, 0),
            clip_of("alpha", 30, 1),
            clip_of("Beta fight", 20, 2),
        ];
        let len = |c: &Clip| match c.title.as_str() {
            "Zed" => Some(Duration::from_secs(5)),
            "alpha" => None,
            _ => Some(Duration::from_secs(50)),
        };
        assert_eq!(arrange(&clips, SortKey::Date, "", len), [0, 1, 2]);
        assert_eq!(arrange(&clips, SortKey::Name, "", len), [1, 2, 0]);
        assert_eq!(arrange(&clips, SortKey::Size, "", len), [1, 2, 0]);
        assert_eq!(arrange(&clips, SortKey::Length, "", len), [2, 0, 1]);
        assert_eq!(arrange(&clips, SortKey::Date, " FIGHT ", len), [2]);
        assert!(arrange(&clips, SortKey::Date, "nope", len).is_empty());
    }

    #[test]
    fn windows_forbids_device_names_and_a_trailing_dot() {
        for bad in [
            "CON",
            "nul",
            "Com1",
            "lpt9.part",
            "AUX ",
            "clip.",
            "a*b",
            "a?",
            "\"a\"",
            "<a>",
            "a|b",
            "a\tb",
        ] {
            assert!(super::windows_forbids(bad), "{bad}");
        }
        for ok in ["Console", "COM10", "my con", "clip"] {
            assert!(!super::windows_forbids(ok), "{ok}");
        }
    }

    #[test]
    fn rename_rules() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mkv");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(dir.path().join("b.mkv"), b"x").unwrap();
        assert_eq!(
            rename_target(&a, " boss fight ").unwrap(),
            dir.path().join("boss fight.mkv")
        );
        assert_eq!(rename_target(&a, "a").unwrap(), a);
        assert!(rename_target(&a, "").is_err());
        assert!(rename_target(&a, "  ").is_err());
        assert!(rename_target(&a, "x/y").is_err());
        assert!(rename_target(&a, "..").is_err());
        #[cfg(windows)]
        for bad in [r"x\y", r"..\y", "C:y", "y:stream", r"\\srv\share\y"] {
            assert!(rename_target(&a, bad).is_err(), "{bad}");
        }
        assert!(rename_target(&a, ".hidden").is_err());
        assert!(rename_target(&a, "b").unwrap_err().contains("exists"));
        assert!(rename_target(&a, &"n".repeat(300)).is_err());
    }

    fn day(y: i16, m: i8, d: i8) -> Date {
        Date::new(y, m, d).unwrap()
    }

    #[test]
    fn day_labels() {
        let today = day(2026, 12, 10);
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(day(2026, 12, 9), today), "Yesterday");
        assert_eq!(
            day_label(day(2026, 12, 8), today),
            "Tuesday 8 December 2026"
        );
        // Yesterday across a month and a year.
        assert_eq!(day_label(day(2025, 12, 31), day(2026, 1, 1)), "Yesterday");
    }

    #[test]
    fn days_group_in_runs() {
        let today = day(2026, 12, 10);
        let days = [
            today,
            today,
            day(2026, 12, 9),
            day(2026, 12, 1),
            day(2026, 12, 1),
        ];
        let groups = day_groups(&days, today);
        let got: Vec<_> = groups
            .iter()
            .map(|g| (g.label.as_deref().unwrap(), g.range.clone()))
            .collect();
        assert_eq!(
            got,
            [
                ("Today", 0..2),
                ("Yesterday", 2..3),
                ("Tuesday 1 December 2026", 3..5)
            ]
        );
        assert!(day_groups(&[], today).is_empty());
        assert_eq!(one_group(3)[0].range, 0..3);
        assert!(one_group(0).is_empty());
    }

    #[test]
    fn column_math() {
        // 240 px cards with 16 px gaps: 3 columns need 752 px.
        assert_eq!(grid_columns(751., 240., 16.), 2);
        assert_eq!(grid_columns(752., 240., 16.), 3);
        assert_eq!(grid_columns(100., 240., 16.), 1);
        assert_eq!(grid_columns(0., 240., 16.), 1);
        // The cards fill the row.
        assert_eq!(card_width(752., 3, 16.), 240.);
        assert_eq!(card_width(800., 3, 16.), 256.);
        assert_eq!(card_width(100., 1, 16.), 100.);
    }

    #[test]
    fn rows_do_not_cross_groups() {
        let groups = [
            Group {
                label: Some("Today".into()),
                range: 0..5,
            },
            Group {
                label: Some("Yesterday".into()),
                range: 5..6,
            },
        ];
        assert_eq!(
            grid_lines(&groups, 3),
            [
                GridLine::Header("Today".into()),
                GridLine::Row(0..3),
                GridLine::Row(3..5),
                GridLine::Header("Yesterday".into()),
                GridLine::Row(5..6),
            ]
        );
        // No label: no header.
        assert_eq!(grid_lines(&one_group(2), 3), [GridLine::Row(0..2)]);
        assert!(grid_lines(&[], 3).is_empty());
    }

    #[test]
    fn arrows_walk_the_grid() {
        // Rows: 0..3, 3..5, 5..6.
        let rows = [0..3, 3..5, 5..6];
        assert_eq!(grid_step(&rows, 2, Arrow::Right), 3);
        assert_eq!(grid_step(&rows, 5, Arrow::Right), 5);
        assert_eq!(grid_step(&rows, 0, Arrow::Left), 0);
        assert_eq!(grid_step(&rows, 3, Arrow::Left), 2);
        assert_eq!(grid_step(&rows, 1, Arrow::Down), 4);
        // The row below is shorter: the last card.
        assert_eq!(grid_step(&rows, 2, Arrow::Down), 4);
        assert_eq!(grid_step(&rows, 4, Arrow::Down), 5);
        assert_eq!(grid_step(&rows, 5, Arrow::Down), 5);
        assert_eq!(grid_step(&rows, 4, Arrow::Up), 1);
        assert_eq!(grid_step(&rows, 5, Arrow::Up), 3);
        assert_eq!(grid_step(&rows, 1, Arrow::Up), 1);
        assert_eq!(grid_step(&[], 0, Arrow::Down), 0);
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(path_hash(Path::new("/a")), path_hash(Path::new("/a")));
        assert_ne!(path_hash(Path::new("/a")), path_hash(Path::new("/b")));
    }
}
