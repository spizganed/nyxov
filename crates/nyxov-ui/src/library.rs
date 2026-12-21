//! Clip library: scan the clip folder and format clip details.
//!
//! The daemon writes `Nyxov_YYYY-MM-DD_HH-MM-SS[_N].<ext>` and Shrink writes
//! `<stem>_<N>mb.mp4`. Save in the editor writes `Edit of <stem>.<ext>`.
//! The UI also lists other video files in the folder.
//! A clip's game is its `game` tag, else its game folder; the search box
//! matches it like the title.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::civil::Date;
use jiff::tz::TimeZone;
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

/// `clip` is in `clips` unchanged. `scan` sorts by (modified, path) newest
/// first, so a binary search finds it. After a rename the order can break;
/// a miss then falls back to a linear scan.
pub fn is_listed(clips: &[Clip], clip: &Clip) -> bool {
    let same =
        |c: &Clip| c.path == clip.path && c.bytes == clip.bytes && c.modified == clip.modified;
    clips
        .binary_search_by(|c| clip.modified.cmp(&c.modified).then(clip.path.cmp(&c.path)))
        .map(|ix| same(&clips[ix]))
        .unwrap_or(false)
        || clips.iter().any(same)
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
            // The file type comes with the listing; only a folder is stat'ed.
            if !e.file_type().ok()?.is_dir() || e.file_name().to_string_lossy().starts_with('.') {
                return None;
            }
            e.metadata().ok()?.modified().ok()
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

/// Which clips the library lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Starred,
    /// Files that the editor saved: `Edit of X`, `Edit N of X`, `X_edit`.
    Edits,
}

/// Whether `path` is a saved edit (`Edit of X`, `Edit N of X`, or the
/// legacy `X_edit[_N]`).
pub fn is_edit(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let numbered = stem
        .strip_prefix("Edit ")
        .and_then(|r| r.split_once(" of "));
    stem.starts_with("Edit of ")
        || numbered.is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || stem.contains("_edit")
}

/// How the clip list is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SortKey {
    /// Newest first.
    #[default]
    Date,
    Oldest,
    /// Largest first.
    Size,
    /// Smallest first.
    Smallest,
    /// Longest first. A clip with no known length goes last.
    Length,
    /// Shortest first. A clip with no known length goes last.
    Shortest,
    /// Title A to Z (case-insensitive).
    Name,
    /// Game label A to Z (clips with no game go last).
    Game,
}

impl SortKey {
    pub const ALL: [Self; 8] = [
        Self::Date,
        Self::Oldest,
        Self::Size,
        Self::Smallest,
        Self::Length,
        Self::Shortest,
        Self::Name,
        Self::Game,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Date => crate::i18n::t("Newest"),
            Self::Oldest => crate::i18n::t("Oldest"),
            Self::Size => crate::i18n::t("Largest"),
            Self::Smallest => crate::i18n::t("Smallest"),
            Self::Length => crate::i18n::t("Longest"),
            Self::Shortest => crate::i18n::t("Shortest"),
            Self::Name => crate::i18n::t("Name"),
            Self::Game => crate::i18n::t("Game"),
        }
    }
}

/// Quick date windows for library filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DatePreset {
    Today,
    Last7Days,
    Last30Days,
}

impl DatePreset {
    pub const ALL: [Self; 3] = [Self::Today, Self::Last7Days, Self::Last30Days];

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => crate::i18n::t("Today"),
            Self::Last7Days => crate::i18n::t("7 days"),
            Self::Last30Days => crate::i18n::t("30 days"),
        }
    }
}

/// Duration buckets for library filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LengthRange {
    Under30s,
    Between30sAnd2m,
    Over2m,
}

impl LengthRange {
    pub const ALL: [Self; 3] = [Self::Under30s, Self::Between30sAnd2m, Self::Over2m];

    pub fn label(self) -> &'static str {
        match self {
            Self::Under30s => crate::i18n::t("Under 30 s"),
            Self::Between30sAnd2m => crate::i18n::t("30 s–2 min"),
            Self::Over2m => crate::i18n::t("Over 2 min"),
        }
    }

    pub fn matches(self, d: Duration) -> bool {
        let secs = d.as_secs();
        match self {
            Self::Under30s => secs < 30,
            Self::Between30sAnd2m => (30..=120).contains(&secs),
            Self::Over2m => secs > 120,
        }
    }
}

/// File size buckets for library filtering (decimal MB, matching `format_size`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SizeRange {
    Under25Mb,
    Between25And100Mb,
    Over100Mb,
}

impl SizeRange {
    pub const ALL: [Self; 3] = [Self::Under25Mb, Self::Between25And100Mb, Self::Over100Mb];

    pub fn label(self) -> &'static str {
        match self {
            Self::Under25Mb => crate::i18n::t("Under 25 MB"),
            Self::Between25And100Mb => crate::i18n::t("25–100 MB"),
            Self::Over100Mb => crate::i18n::t("Over 100 MB"),
        }
    }

    pub fn matches(self, bytes: u64) -> bool {
        match self {
            Self::Under25Mb => bytes < 25_000_000,
            Self::Between25And100Mb => (25_000_000..=100_000_000).contains(&bytes),
            Self::Over100Mb => bytes > 100_000_000,
        }
    }
}

/// Container formats exposed in the library filter bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Format {
    Mp4,
    Mkv,
}

impl Format {
    pub const ALL: [Self; 2] = [Self::Mp4, Self::Mkv];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mkv => "MKV",
        }
    }

    pub fn matches(self, path: &Path) -> bool {
        let ext = path.extension().and_then(|e| e.to_str());
        match self {
            Self::Mp4 => ext.is_some_and(|e| e.eq_ignore_ascii_case("mp4")),
            Self::Mkv => ext.is_some_and(|e| e.eq_ignore_ascii_case("mkv")),
        }
    }
}

/// Parse a `YYYY-MM-DD` string into a calendar date.
pub fn parse_date(s: &str) -> Option<Date> {
    let s = s.trim();
    if s.len() != 10 {
        return None;
    }
    s.parse::<Date>().ok()
}

/// Local calendar date for a `SystemTime` using a pre-fetched `TimeZone`.
fn local_date_in(t: SystemTime, tz: &TimeZone) -> Option<Date> {
    jiff::Timestamp::try_from(t)
        .ok()
        .map(|ts| ts.to_zoned_datetime(tz.clone()).date())
}

/// Local calendar date for a `SystemTime`.
#[cfg(test)]
fn local_date(t: SystemTime) -> Option<Date> {
    local_date_in(t, &TimeZone::system())
}

/// Active facet filters in the library.
/// Groups combine with AND; selections inside a group combine with OR.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryFilters {
    pub games: BTreeSet<String>,
    pub dates: BTreeSet<DatePreset>,
    pub date_from: Option<Date>,
    pub date_to: Option<Date>,
    pub lengths: BTreeSet<LengthRange>,
    pub sizes: BTreeSet<SizeRange>,
    pub formats: BTreeSet<Format>,
}

impl LibraryFilters {
    /// Active selections inside the collapsed Filters panel (excludes game chips).
    pub fn advanced_count(&self) -> usize {
        self.dates.len()
            + usize::from(self.date_from.is_some() || self.date_to.is_some())
            + self.lengths.len()
            + self.sizes.len()
            + self.formats.len()
    }

    /// True when no game chip or advanced filter is active.
    pub fn is_empty(&self) -> bool {
        self.games.is_empty() && self.advanced_count() == 0
    }

    /// Clear everything inside the collapsed Filters panel, keeping game chips.
    pub fn clear_advanced(&mut self) {
        self.dates.clear();
        self.date_from = None;
        self.date_to = None;
        self.lengths.clear();
        self.sizes.clear();
        self.formats.clear();
    }

    /// Clear all game and advanced filters.
    pub fn clear_all(&mut self) {
        self.games.clear();
        self.clear_advanced();
    }

    fn matches_date(
        &self,
        modified: SystemTime,
        today: Option<Date>,
        now: SystemTime,
        tz: &TimeZone,
    ) -> bool {
        let has_custom = self.date_from.is_some() || self.date_to.is_some();
        if self.dates.is_empty() && !has_custom {
            return true;
        }
        let preset_hit = self.dates.iter().any(|preset| match preset {
            DatePreset::Today => {
                if let (Some(clip_d), Some(now_d)) = (local_date_in(modified, tz), today) {
                    clip_d == now_d
                } else {
                    now.duration_since(modified)
                        .is_ok_and(|age| age < Duration::from_secs(86_400))
                }
            }
            DatePreset::Last7Days => now
                .duration_since(modified)
                .is_ok_and(|age| age <= Duration::from_secs(7 * 86_400)),
            DatePreset::Last30Days => now
                .duration_since(modified)
                .is_ok_and(|age| age <= Duration::from_secs(30 * 86_400)),
        });
        if preset_hit {
            return true;
        }
        if has_custom {
            let Some(clip_d) = local_date_in(modified, tz) else {
                return false;
            };
            let after_from = self.date_from.is_none_or(|f| clip_d >= f);
            let before_to = self.date_to.is_none_or(|t| clip_d <= t);
            return after_from && before_to;
        }
        false
    }

    /// Whether one clip matches all active filter groups.
    pub fn matches(
        &self,
        clip: &Clip,
        duration: Option<Duration>,
        game: Option<&str>,
        today: Option<Date>,
        now: SystemTime,
    ) -> bool {
        self.matches_in(clip, duration, game, today, now, &TimeZone::system())
    }

    fn matches_in(
        &self,
        clip: &Clip,
        duration: Option<Duration>,
        game: Option<&str>,
        today: Option<Date>,
        now: SystemTime,
        tz: &TimeZone,
    ) -> bool {
        if !self.games.is_empty() && !game.is_some_and(|g| self.games.contains(g)) {
            return false;
        }
        if !self.matches_date(clip.modified, today, now, tz) {
            return false;
        }
        if !self.lengths.is_empty()
            && !duration.is_some_and(|d| self.lengths.iter().any(|r| r.matches(d)))
        {
            return false;
        }
        if !self.sizes.is_empty() && !self.sizes.iter().any(|r| r.matches(clip.bytes)) {
            return false;
        }
        if !self.formats.is_empty() && !self.formats.iter().any(|f| f.matches(&clip.path)) {
            return false;
        }
        true
    }
}

/// Distinct game labels present in `clips` with their counts, sorted by
/// count descending then name ascending (case-insensitive).
pub fn game_counts(clips: &[Clip], game: impl Fn(&Clip) -> Option<String>) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for clip in clips {
        if let Some(label) = game(clip) {
            *counts.entry(label).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|(na, ca), (nb, cb)| {
        cb.cmp(ca)
            .then_with(|| na.to_lowercase().cmp(&nb.to_lowercase()))
            .then_with(|| na.cmp(nb))
    });
    out
}

/// What a search matches, lowercase: the title, a newline, the game.
pub fn search_keys(clips: &[Clip], game: impl Fn(&Clip) -> Option<String>) -> Vec<String> {
    clips
        .iter()
        .map(|c| {
            let mut key = c.title.to_lowercase();
            if let Some(g) = game(c) {
                key.push('\n');
                key.push_str(&g.to_lowercase());
            }
            key
        })
        .collect()
}

/// A search text and the `search_keys` of the clips it runs on.
pub struct Search<'a> {
    pub query: &'a str,
    pub keys: &'a [String],
}

/// `arrange_with` that builds the keys itself, for a one-off call.
pub fn arrange(
    clips: &[Clip],
    key: SortKey,
    query: &str,
    filters: &LibraryFilters,
    now: SystemTime,
    duration: impl Fn(&Clip) -> Option<Duration>,
    game: impl Fn(&Clip) -> Option<String>,
) -> Vec<usize> {
    let keys = if query.trim().is_empty() {
        Vec::new()
    } else {
        search_keys(clips, &game)
    };
    let search = Search { query, keys: &keys };
    arrange_with(clips, key, search, filters, now, duration, game)
}

/// Indices into `clips` (newest first) that match the search and `filters`,
/// in the order of `key`. The query is a case-insensitive part of the title
/// or the game. All reads go through caller-provided cached metadata.
pub fn arrange_with(
    clips: &[Clip],
    key: SortKey,
    search: Search,
    filters: &LibraryFilters,
    now: SystemTime,
    duration: impl Fn(&Clip) -> Option<Duration>,
    game: impl Fn(&Clip) -> Option<String>,
) -> Vec<usize> {
    let query = search.query.trim().to_lowercase();
    let tz = TimeZone::system();
    let today = (!filters.dates.is_empty())
        .then(|| local_date_in(now, &tz))
        .flatten();
    let games: Vec<Option<String>> = if !filters.games.is_empty() || key == SortKey::Game {
        clips.iter().map(&game).collect()
    } else {
        Vec::new()
    };
    let mut shown: Vec<usize> = (0..clips.len())
        .filter(|&ix| {
            let clip = &clips[ix];
            let g = games.get(ix).and_then(Option::as_deref);
            if !query.is_empty() && !search.keys.get(ix).is_some_and(|k| k.contains(&query)) {
                return false;
            }
            if filters.is_empty() {
                return true;
            }
            let dur = if filters.lengths.is_empty() {
                None
            } else {
                duration(clip)
            };
            filters.matches_in(clip, dur, g, today, now, &tz)
        })
        .collect();
    // The sort is stable: equal clips keep the newest-first order.
    match key {
        SortKey::Date => {}
        SortKey::Oldest => shown.reverse(),
        SortKey::Size => shown.sort_by_key(|&ix| std::cmp::Reverse(clips[ix].bytes)),
        SortKey::Smallest => shown.sort_by_key(|&ix| clips[ix].bytes),
        SortKey::Length => shown.sort_by_key(|&ix| std::cmp::Reverse(duration(&clips[ix]))),
        SortKey::Shortest => {
            shown.sort_by_key(|&ix| {
                let d = duration(&clips[ix]);
                (d.is_none(), d)
            });
        }
        SortKey::Name => shown.sort_by_cached_key(|&ix| clips[ix].title.to_lowercase()),
        SortKey::Game => {
            shown.sort_by_cached_key(|&ix| {
                let g = games.get(ix).and_then(Option::as_deref);
                (g.is_none(), g.map(str::to_lowercase).unwrap_or_default())
            });
        }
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
/// "HH:MM:SS"; the date is in the detail line. Other names stay.
pub fn title_for(stem: &str) -> String {
    let Some(rest) = stem.strip_prefix("Nyxov_") else {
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
    let mut title = time.replace('-', ":");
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
            ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_default()
}

/// The line under a card title: the game (if known), size and date.
pub fn card_detail(clip: &Clip, game: Option<&str>) -> String {
    let rest = format!(
        "{} \u{b7} {}",
        format_size(clip.bytes),
        format_date(clip.modified)
    );
    match game {
        Some(g) => format!("{g} \u{b7} {rest}"),
        None => rest,
    }
}

/// The game of a clip: its tag, else the name of its game folder (a clip
/// directly in `root` has none).
pub fn game_label(clip: &Clip, tag: Option<&str>, root: &Path) -> Option<String> {
    tag.map(str::to_string).or_else(|| {
        let dir = clip.path.parent().filter(|d| *d != root)?;
        let name = dir.file_name()?.to_str()?;
        (!name.starts_with('.')).then(|| name.to_string())
    })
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

/// Lay `count` cards out in rows of `cols`.
pub fn grid_rows(count: usize, cols: usize) -> Vec<Range<usize>> {
    let cols = cols.max(1);
    (0..count)
        .step_by(cols)
        .map(|at| at..(at + cols).min(count))
        .collect()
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
        "{duration} \u{b7} {} \u{b7} {}",
        format_size(clip.bytes),
        format_date(clip.modified)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_for("Nyxov_2026-12-09_14-03-22"), "14:03:22");
        assert_eq!(title_for("Nyxov_2026-12-09_14-03-22_2"), "14:03:22 (2)");
        assert_eq!(
            title_for("Nyxov_2026-12-09_14-03-22_10mb"),
            "14:03:22, shrunk to 10 MB"
        );
        assert_eq!(
            title_for("Nyxov_2026-12-09_14-03-22_edit_2"),
            "14:03:22, edited (2)"
        );
        assert_eq!(title_for("my boss fight"), "my boss fight");
        assert_eq!(title_for("Nyxov_notes"), "Nyxov_notes");
        assert_eq!(
            title_for("Nyxov_2026-12-09_14-03-22_x"),
            "Nyxov_2026-12-09_14-03-22_x"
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
    fn is_listed_finds_the_clip_unchanged_only() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let clip = |name: &str, bytes, s| Clip {
            path: PathBuf::from(name),
            title: name.into(),
            bytes,
            modified: at(s),
        };
        // Newest first, then path descending, as `scan` sorts.
        let clips = vec![clip("b", 1, 9), clip("a", 1, 9), clip("z", 1, 5)];
        assert!(clips.iter().all(|c| is_listed(&clips, c)));
        assert!(!is_listed(&clips, &clip("a", 2, 9)));
        assert!(!is_listed(&clips, &clip("a", 1, 8)));
        assert!(!is_listed(&clips, &clip("c", 1, 9)));
        // An unsorted list still finds it.
        let odd = vec![clip("a", 1, 1), clip("b", 1, 2)];
        assert!(is_listed(&odd, &odd[0]));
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
        write("Nyxov_2026-12-09_14-03-22.mkv", b"x", 100);
        write("Nyxov_2026-12-09_14-05-00.mkv", b"x", 10);
        write("other.MP4", b"x", 50);
        write("empty.mkv", b"", 1);
        write(".hidden.mkv", b"x", 1);
        write("notes.txt", b"x", 1);
        let clips = scan(dir.path()).unwrap();
        let titles: Vec<_> = clips.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["14:05:00", "other", "14:03:22"]);
        assert!(matches!(
            scan(&dir.path().join("nope")),
            Err(ScanError::Missing(_))
        ));
    }

    #[test]
    fn scan_finds_clips_in_subfolders_one_level_down() {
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
        let none = |_: &Clip| None;
        let len = |c: &Clip| match c.title.as_str() {
            "Zed" => Some(Duration::from_secs(5)),
            "alpha" => None,
            _ => Some(Duration::from_secs(50)),
        };
        let game = |c: &Clip| match c.title.as_str() {
            "Zed" => Some("Elden Ring".to_string()),
            "Beta fight" => Some("CS2".to_string()),
            _ => None,
        };
        let no_f = LibraryFilters::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        assert_eq!(
            arrange(&clips, SortKey::Date, "", &no_f, now, len, none),
            [0, 1, 2]
        );
        assert_eq!(
            arrange(&clips, SortKey::Oldest, "", &no_f, now, len, none),
            [2, 1, 0]
        );
        assert_eq!(
            arrange(&clips, SortKey::Size, "", &no_f, now, len, none),
            [1, 2, 0]
        );
        assert_eq!(
            arrange(&clips, SortKey::Smallest, "", &no_f, now, len, none),
            [0, 2, 1]
        );
        assert_eq!(
            arrange(&clips, SortKey::Length, "", &no_f, now, len, none),
            [2, 0, 1]
        );
        assert_eq!(
            arrange(&clips, SortKey::Shortest, "", &no_f, now, len, none),
            [0, 2, 1]
        );
        assert_eq!(
            arrange(&clips, SortKey::Name, "", &no_f, now, len, none),
            [1, 2, 0]
        );
        assert_eq!(
            arrange(&clips, SortKey::Game, "", &no_f, now, len, game),
            [2, 0, 1]
        );
        assert_eq!(
            arrange(&clips, SortKey::Date, " FIGHT ", &no_f, now, len, none),
            [2]
        );
        assert!(arrange(&clips, SortKey::Date, "nope", &no_f, now, len, none).is_empty());
        assert_eq!(
            arrange(&clips, SortKey::Date, "elden", &no_f, now, len, game),
            [0]
        );
    }

    #[test]
    fn search_keys_match_title_or_game_in_any_case() {
        let clip = |title: &str| Clip {
            path: PathBuf::from(title),
            title: title.into(),
            bytes: 1,
            modified: SystemTime::UNIX_EPOCH,
        };
        let clips = vec![clip("Boss FIGHT"), clip("Zed")];
        let game = |c: &Clip| (c.title == "Zed").then(|| "Elden Ring".to_string());
        let keys = search_keys(&clips, game);
        assert_eq!(keys, ["boss fight", "zed\nelden ring"]);
        let f = LibraryFilters::default();
        let at = SystemTime::UNIX_EPOCH;
        let run = |q| {
            let s = Search {
                query: q,
                keys: &keys,
            };
            arrange_with(&clips, SortKey::Date, s, &f, at, |_| None, game)
        };
        assert_eq!(run(" FIGHT "), [0]);
        assert_eq!(run("ELDEN"), [1]);
        assert_eq!(run(""), [0, 1]);
        assert!(run("nope").is_empty());
    }

    #[test]
    fn game_counts_sorted_by_count_then_name() {
        let clips = [
            clip_of("a", 1, 0),
            clip_of("b", 1, 1),
            clip_of("c", 1, 2),
            clip_of("d", 1, 3),
            clip_of("e", 1, 4),
        ];
        let game = |c: &Clip| match c.title.as_str() {
            "a" | "b" => Some("Valorant".into()),
            "c" => Some("Apex".into()),
            "d" => Some("CS2".into()),
            _ => None,
        };
        assert_eq!(
            game_counts(&clips, game),
            vec![
                ("Valorant".into(), 2),
                ("Apex".into(), 1),
                ("CS2".into(), 1),
            ]
        );
    }

    #[test]
    fn library_filters_or_within_group_and_across_groups() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let make = |name: &str, bytes: u64, age_secs: u64| Clip {
            path: format!("/c/{name}").into(),
            title: name.into(),
            bytes,
            modified: now - Duration::from_secs(age_secs),
        };
        let clips = [
            make("a.mp4", 10_000_000, 60),
            make("b.mkv", 50_000_000, 3 * 86_400),
            make("c.mp4", 150_000_000, 20 * 86_400),
            make("d.mkv", 5_000_000, 45 * 86_400),
        ];
        let len = |c: &Clip| match c.title.as_str() {
            "a.mp4" => Some(Duration::from_secs(15)),
            "b.mkv" => Some(Duration::from_secs(60)),
            "c.mp4" => Some(Duration::from_secs(180)),
            _ => None,
        };
        let game = |c: &Clip| match c.title.as_str() {
            "a.mp4" => Some("CS2".into()),
            "b.mkv" => Some("Elden Ring".into()),
            "c.mp4" => Some("CS2".into()),
            _ => Some("Hades".into()),
        };

        // Multi-select games (OR).
        let mut f = LibraryFilters::default();
        f.games.insert("CS2".into());
        f.games.insert("Hades".into());
        assert_eq!(
            arrange(&clips, SortKey::Date, "", &f, now, len, game),
            [0, 2, 3]
        );
        assert_eq!(f.advanced_count(), 0);

        // AND across groups: game CS2 AND format mp4 AND length over 2 min.
        f.formats.insert(Format::Mp4);
        f.lengths.insert(LengthRange::Over2m);
        assert_eq!(arrange(&clips, SortKey::Date, "", &f, now, len, game), [2]);
        assert_eq!(f.advanced_count(), 2);

        // OR within size group.
        let mut fs = LibraryFilters::default();
        fs.sizes.insert(SizeRange::Under25Mb);
        fs.sizes.insert(SizeRange::Over100Mb);
        assert_eq!(
            arrange(&clips, SortKey::Date, "", &fs, now, len, game),
            [0, 2, 3]
        );

        // Date presets: 7 days matches clips 0 and 1.
        let mut fd = LibraryFilters::default();
        fd.dates.insert(DatePreset::Last7Days);
        assert_eq!(
            arrange(&clips, SortKey::Date, "", &fd, now, len, game),
            [0, 1]
        );

        // Custom date bounds: inclusive on local calendar dates.
        let fc = LibraryFilters {
            date_from: local_date(clips[2].modified),
            date_to: local_date(clips[1].modified),
            ..Default::default()
        };
        assert_eq!(
            arrange(&clips, SortKey::Date, "", &fc, now, len, game),
            [1, 2]
        );
        assert_eq!(parse_date("2026-12-20").unwrap().year(), 2026);
        assert!(parse_date("not-a-date").is_none());

        // Clear advanced keeps games; clear all clears everything.
        f.clear_advanced();
        assert_eq!(f.advanced_count(), 0);
        assert_eq!(f.games.len(), 2);
        f.clear_all();
        assert!(f.is_empty());
    }

    #[test]
    fn game_is_the_tag_else_the_folder() {
        let root = Path::new("/c");
        let mut c = clip_of("a", 1, 0);
        assert_eq!(game_label(&c, None, root), None);
        assert_eq!(game_label(&c, Some("Cs2"), root).as_deref(), Some("Cs2"));
        c.path = "/c/Elden Ring/a.mkv".into();
        assert_eq!(game_label(&c, None, root).as_deref(), Some("Elden Ring"));
        assert_eq!(game_label(&c, Some("Cs2"), root).as_deref(), Some("Cs2"));
        let line = card_detail(&c, Some("Cs2"));
        assert!(line.starts_with("Cs2 \u{b7} "));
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
    fn rows_fill_left_to_right() {
        assert_eq!(grid_rows(5, 3), [0..3, 3..5]);
        assert_eq!(grid_rows(2, 0), [0..1, 1..2]);
        assert!(grid_rows(0, 3).is_empty());
    }

    #[test]
    fn edits_and_old_sorts() {
        for yes in [
            "Edit of A",
            "Edit 2 of A",
            "Nyxov_2026-12-09_14-03-22_edit_2",
        ] {
            assert!(is_edit(Path::new(&format!("/c/{yes}.mkv"))), "{yes}");
        }
        for no in ["Editor", "Edit of", "Edit x of A", "Replay"] {
            assert!(!is_edit(Path::new(&format!("/c/{no}.mkv"))), "{no}");
        }
        let old: SortKey = serde_json::from_str("\"name\"").unwrap();
        assert_eq!(old, SortKey::Name);
        let game: SortKey = serde_json::from_str("\"game\"").unwrap();
        assert_eq!(game, SortKey::Game);
        let smallest: SortKey = serde_json::from_str("\"smallest\"").unwrap();
        assert_eq!(smallest, SortKey::Smallest);
        let shortest: SortKey = serde_json::from_str("\"shortest\"").unwrap();
        assert_eq!(shortest, SortKey::Shortest);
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
