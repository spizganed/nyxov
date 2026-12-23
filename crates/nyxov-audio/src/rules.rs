//! Track routing: the tracks, the user rules and the pure classifier.

use serde::{Deserialize, Serialize};

use crate::graph::{NodeInfo, NodeKind};

/// One logical audio track of a clip.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Track {
    /// The sum of all other tracks. It is the first track of a split clip,
    /// so a player that plays track 1 plays everything. No stream routes
    /// to it: the mixer adds every stream to it.
    All,
    /// The microphone.
    Mic,
    /// All desktop audio in a single track (used when `split == false`).
    Desktop,
    /// One track per application (e.g. "Deadlock", "Discord", "Spotify").
    App(String),
}

impl Track {
    /// The track title in the container.
    pub fn title(&self) -> &str {
        match self {
            Track::All => "All",
            Track::Mic => "Mic",
            Track::Desktop => "Desktop",
            Track::App(name) => name.as_str(),
        }
    }
}

/// Which classes of desktop apps are kept by routing rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioScope {
    /// Keep all non-excluded apps.
    #[default]
    All,
    /// Keep games and voice chat; drop browsers and music/media players.
    GameAndVoice,
    /// Keep games only; drop voice chat, browsers and music/media players.
    GameOnly,
}

const BROWSER_APPS: &[&str] = &[
    "firefox",
    "chrome",
    "chromium",
    "brave",
    "msedge",
    "edge",
    "opera",
    "vivaldi",
    "zen",
    "librewolf",
    "waterfox",
];

const MEDIA_APPS: &[&str] = &[
    "spotify",
    "spotifast",
    "tidal",
    "rhythmbox",
    "elisa",
    "amberol",
    "foobar2000",
    "vlc",
    "mpv",
    "audacious",
    "clementine",
    "strawberry",
    "deadbeef",
    "ytmdesktop",
    "youtube music",
    "youtube-music",
    "deezer",
    "qobuz",
    "cider",
    "apple music",
    "applemusic",
    "itunes",
    "amazon music",
    "plexamp",
    "feishin",
    "musicbee",
    "aimp",
    "winamp",
    "haruna",
    "celluloid",
];

const VOICE_APPS: &[&str] = &[
    "discord",
    "vesktop",
    "vencord",
    "webcord",
    "armcord",
    "legcord",
    "teamspeak",
    "ts3client",
    "ts5client",
    "mumble",
    "telegram",
    "slack",
    "zoom",
    "skype",
    "element",
    "guilded",
    "revolt",
];

/// User routing rules. A pattern matches an app when the lowercase
/// process binary or application name is equal to the pattern, or starts
/// with the pattern followed by a character that is not a letter or digit
/// (`firefox` matches `firefox-bin` and `Firefox Nightly`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingRules {
    /// `true` gives each active app its own track (plus `All` and `Mic`).
    /// `false` puts all app streams into one `Desktop` track (plus `Mic`).
    pub split: bool,
    /// `false` records no `Mic` track and opens no capture on the default source.
    pub mic: bool,
    /// Apps that Nyxov never captures (e.g. copyrighted music or private calls).
    pub exclude: Vec<String>,
    /// App scope filter for audio presets.
    pub scope: AudioScope,
    /// `true` mixes everything into one single `Track::All` track.
    pub single_track: bool,
}

impl Default for RoutingRules {
    fn default() -> Self {
        Self {
            split: true,
            mic: true,
            exclude: Vec::new(),
            scope: AudioScope::All,
            single_track: false,
        }
    }
}

impl RoutingRules {
    /// The fixed base tracks opened at pipeline start, in file order.
    /// When `split` is true, per-app [`Track::App`] tracks are added
    /// dynamically as apps play audio.
    pub fn tracks(&self) -> Vec<Track> {
        if self.single_track {
            return vec![Track::All];
        }
        let base = if self.split {
            Track::All
        } else {
            Track::Desktop
        };
        if self.mic {
            vec![base, Track::Mic]
        } else {
            vec![base]
        }
    }
}

/// Audio settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Opus bitrate of each track in kbit/s.
    pub bitrate_kbps: u32,
    pub routing: RoutingRules,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            bitrate_kbps: 128,
            routing: RoutingRules::default(),
        }
    }
}

/// True when `pattern` matches `name` (see [`RoutingRules`]).
fn matches(pattern: &str, name: &str) -> bool {
    let p = pattern.to_lowercase();
    let n = name.to_lowercase();
    // Process binaries can come with a path.
    let n = n.rsplit(['/', '\\']).next().unwrap_or(&n);
    if p.is_empty() {
        return false;
    }
    n == p
        || n.strip_prefix(p.as_str())
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| !c.is_alphanumeric())
}

fn any_match(list: &[String], node: &NodeInfo) -> bool {
    let names = [node.binary.as_deref(), node.app_name.as_deref()];
    list.iter()
        .any(|p| names.iter().flatten().any(|n| matches(p, n)))
}

/// The apps that a clip can be about when only their sound is known: no
/// music player and no voice chat, and a browser only when nothing else
/// plays.
pub fn clip_subjects(apps: Vec<&str>) -> Vec<&str> {
    let is = |list: &[&str], app: &str| list.iter().any(|p| matches(p, app));
    let (browsers, others): (Vec<&str>, Vec<&str>) = apps
        .into_iter()
        .filter(|a| !is(MEDIA_APPS, a) && !is(VOICE_APPS, a))
        .partition(|a| is(BROWSER_APPS, a));
    if others.is_empty() { browsers } else { others }
}

fn any_match_static(list: &[&str], node: &NodeInfo) -> bool {
    let names = [node.binary.as_deref(), node.app_name.as_deref()];
    list.iter()
        .any(|p| names.iter().flatten().any(|n| matches(p, n)))
}

fn excluded_by_scope(scope: AudioScope, node: &NodeInfo) -> bool {
    match scope {
        AudioScope::All => false,
        AudioScope::GameAndVoice => {
            any_match_static(BROWSER_APPS, node) || any_match_static(MEDIA_APPS, node)
        }
        AudioScope::GameOnly => {
            any_match_static(BROWSER_APPS, node)
                || any_match_static(MEDIA_APPS, node)
                || any_match_static(VOICE_APPS, node)
        }
    }
}

fn is_nyxov_token(token: &str) -> bool {
    let base = token
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .trim();
    let base = base.strip_suffix(".exe").unwrap_or(base).trim();
    base == "nyxov"
        || base
            .strip_prefix("nyxov")
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| !c.is_alphanumeric())
}

pub(crate) fn is_nyxov_name(raw: &str) -> bool {
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    if is_nyxov_token(&lower) {
        return true;
    }
    let mut rest = lower.as_str();
    while let Some((_, after_open)) = rest.split_once('[') {
        let Some((inside, after_close)) = after_open.split_once(']') else {
            break;
        };
        if is_nyxov_token(inside) {
            return true;
        }
        rest = after_close;
    }
    false
}

/// True when `node` belongs to Nyxov itself (e.g. daemon save chime or UI clip preview).
fn is_self_node(node: &NodeInfo) -> bool {
    is_nyxov_name(&node.node_name)
        || node.app_name.as_deref().is_some_and(is_nyxov_name)
        || node.binary.as_deref().is_some_and(is_nyxov_name)
}

fn is_generic_app_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "" | "webrtc voiceengine"
            | "chromium"
            | "chromium input"
            | "wine64-preloader"
            | "wine-preloader"
            | "fmod"
            | "sdl application"
            | "alsa plug-in"
            | "openal soft"
            | "pulseaudio"
    ) || lower.starts_with("alsa plug-in [")
}

/// A friendly label for an app or exe name: the base name without `.exe`,
/// a plain lowercase word title-cased (`spotify` gives `Spotify`).
pub fn clean_label(raw: &str) -> String {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base)
        .trim();
    if base.is_empty() {
        return String::new();
    }
    // Capitalize plain lowercase words like "spotify" -> "Spotify", while
    // leaving mixed-case or alphanumeric names like "cs2" or "Discord" intact.
    if base.chars().all(|c| c.is_ascii_lowercase()) {
        let mut chars = base.chars();
        if let Some(first) = chars.next() {
            return format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
        }
    }
    base.to_string()
}

/// Human-readable track name for a PipeWire `AppOutput` node.
/// Collapses generic engine names (like `WEBRTC VoiceEngine` under `Discord`)
/// onto the real application name so multi-stream apps share one track.
pub fn display_app_name(node: &NodeInfo) -> String {
    if let Some(app) = node.app_name.as_deref()
        && !is_generic_app_name(app)
    {
        let label = clean_label(app);
        if !label.is_empty() {
            return label;
        }
    }
    if let Some(bin) = node.binary.as_deref() {
        let label = clean_label(bin);
        if !label.is_empty() {
            return label;
        }
    }
    if let Some(app) = node.app_name.as_deref() {
        let label = clean_label(app);
        if !label.is_empty() {
            return label;
        }
    }
    let label = clean_label(&node.node_name);
    if !label.is_empty() {
        label
    } else {
        "Other".to_string()
    }
}

/// The track of one node, or `None` when Nyxov does not capture it.
///
/// - A source goes to `Mic` only when it is the default source and `rules.mic` is on.
/// - Nyxov's own audio nodes (save chime, preview playback) always return `None`.
/// - Excluded apps (`rules.exclude`) return `None`.
/// - With `split` off, every app stream goes to `Desktop`.
/// - With `split` on, each app gets its own `Track::App(name)` track.
pub fn classify(
    node: &NodeInfo,
    rules: &RoutingRules,
    _focused_app: Option<&str>,
) -> Option<Track> {
    match node.kind {
        NodeKind::Source { is_default } => (is_default && rules.mic).then_some(Track::Mic),
        NodeKind::AppOutput => {
            if is_self_node(node)
                || any_match(&rules.exclude, node)
                || excluded_by_scope(rules.scope, node)
            {
                return None;
            }
            if rules.single_track || !rules.split {
                return Some(Track::Desktop);
            }
            Some(Track::App(display_app_name(node)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(binary: &str, name: &str) -> NodeInfo {
        NodeInfo {
            id: 1,
            serial: 10,
            node_name: String::new(),
            kind: NodeKind::AppOutput,
            app_name: Some(name.into()),
            binary: Some(binary.into()),
        }
    }

    fn source(is_default: bool) -> NodeInfo {
        NodeInfo {
            id: 2,
            serial: 20,
            node_name: "alsa_input.usb".into(),
            kind: NodeKind::Source { is_default },
            app_name: None,
            binary: None,
        }
    }

    #[test]
    fn per_app_classification_and_names() {
        let r = RoutingRules::default();
        // Generic WebRTC engine name collapses onto the Discord binary name.
        assert_eq!(
            classify(&app("Discord", "WEBRTC VoiceEngine"), &r, None),
            Some(Track::App("Discord".into()))
        );
        assert_eq!(
            classify(&app("firefox-bin", "Firefox"), &r, None),
            Some(Track::App("Firefox".into()))
        );
        assert_eq!(
            classify(&app("/opt/spotify/spotify", "spotify"), &r, None),
            Some(Track::App("Spotify".into()))
        );
        // Wine/Proton .exe suffix is stripped.
        assert_eq!(
            classify(&app("project8.exe", "FMOD"), &r, None),
            Some(Track::App("project8".into()))
        );
        assert_eq!(
            classify(&app("cs2", "cs2"), &r, None),
            Some(Track::App("cs2".into()))
        );
    }

    #[test]
    fn exclude_list_drops_matching_apps() {
        let r = RoutingRules {
            exclude: vec!["spotify".into()],
            ..RoutingRules::default()
        };
        assert_eq!(
            classify(&app("/opt/spotify/spotify", "spotify"), &r, None),
            None
        );
        assert_eq!(
            classify(&app("Discord", "Discord"), &r, None),
            Some(Track::App("Discord".into()))
        );
    }

    #[test]
    fn nyxov_own_nodes_are_always_excluded() {
        let split_on = RoutingRules::default();
        let split_off = RoutingRules {
            split: false,
            ..RoutingRules::default()
        };

        let self_nodes = [
            app("nyxov-ui", "Nyxov"),
            app("/usr/bin/nyxov-ui", "nyxov-ui"),
            app("/usr/bin/nyxov-daemon", "nyxov-daemon"),
            app("nyxov-daemon", "PipeWire ALSA [nyxov-daemon]"),
            NodeInfo {
                id: 1,
                serial: 10,
                node_name: "PipeWire ALSA [nyxov-daemon]".into(),
                kind: NodeKind::AppOutput,
                app_name: Some("PipeWire ALSA [nyxov-daemon]".into()),
                binary: None,
            },
            NodeInfo {
                id: 1,
                serial: 10,
                node_name: "ALSA plug-in [nyxov-daemon]".into(),
                kind: NodeKind::AppOutput,
                app_name: None,
                binary: None,
            },
            NodeInfo {
                id: 1,
                serial: 10,
                node_name: "Nyxov".into(),
                kind: NodeKind::AppOutput,
                app_name: Some("Nyxov".into()),
                binary: None,
            },
            app("C:\\Program Files\\Nyxov\\nyxov-ui.exe", "Nyxov"),
            app("nyxov-daemon.exe", "nyxov-daemon"),
            app("nyxov.exe", "Nyxov"),
        ];

        for node in &self_nodes {
            assert_eq!(classify(node, &split_on, None), None, "node={node:?}");
            assert_eq!(classify(node, &split_off, None), None, "node={node:?}");
        }

        // Unrelated bracketed ALSA apps still classify normally.
        let firefox_alsa = NodeInfo {
            id: 1,
            serial: 10,
            node_name: "PipeWire ALSA [firefox]".into(),
            kind: NodeKind::AppOutput,
            app_name: Some("PipeWire ALSA [firefox]".into()),
            binary: Some("firefox".into()),
        };
        assert_eq!(
            classify(&firefox_alsa, &split_on, None),
            Some(Track::App("PipeWire ALSA [firefox]".into()))
        );
    }

    #[test]
    fn sources() {
        let r = RoutingRules::default();
        assert_eq!(classify(&source(true), &r, None), Some(Track::Mic));
        assert_eq!(classify(&source(false), &r, None), None);
    }

    #[test]
    fn split_off() {
        let r = RoutingRules {
            split: false,
            ..RoutingRules::default()
        };
        assert_eq!(
            classify(&app("discord", "Discord"), &r, None),
            Some(Track::Desktop)
        );
        assert_eq!(classify(&source(true), &r, None), Some(Track::Mic));
        assert_eq!(r.tracks(), vec![Track::Desktop, Track::Mic]);
    }

    #[test]
    fn mic_off_drops_the_mic_track_and_source() {
        for split in [true, false] {
            let r = RoutingRules {
                split,
                mic: false,
                ..RoutingRules::default()
            };
            let base = if split { Track::All } else { Track::Desktop };
            assert_eq!(r.tracks(), vec![base]);
            assert_eq!(classify(&source(true), &r, None), None);
            assert_eq!(classify(&source(false), &r, None), None);
        }
    }

    #[test]
    fn split_starts_with_all_and_mic() {
        assert_eq!(
            RoutingRules::default().tracks(),
            vec![Track::All, Track::Mic]
        );
    }

    #[test]
    fn config_toml_defaults() {
        let c: AudioConfig = toml::from_str("[routing]\nsplit = false\n").unwrap();
        assert_eq!(c.bitrate_kbps, 128);
        assert!(!c.routing.split);
        let c: AudioConfig = toml::from_str("bitrate_kbps = 96\n").unwrap();
        assert_eq!(c.bitrate_kbps, 96);
        assert!(c.routing.split);
        assert_eq!(c.routing.scope, AudioScope::All);
        assert!(!c.routing.single_track);
    }

    #[test]
    fn a_clip_is_about_no_music_player() {
        let of = clip_subjects;
        assert_eq!(of(vec!["Spotifast", "Firefox"]), ["Firefox"]);
        assert_eq!(of(vec!["Firefox", "Cs2", "Discord"]), ["Cs2"]);
        assert!(of(vec!["Spotify", "Discord"]).is_empty());
    }

    #[test]
    fn scope_filters_browsers_media_and_voice() {
        let all = RoutingRules {
            scope: AudioScope::All,
            ..RoutingRules::default()
        };
        let gv = RoutingRules {
            scope: AudioScope::GameAndVoice,
            ..RoutingRules::default()
        };
        let game = RoutingRules {
            scope: AudioScope::GameOnly,
            ..RoutingRules::default()
        };

        let cs2 = app("cs2", "cs2");
        let discord = app("Discord", "WEBRTC VoiceEngine");
        let vesktop = app("vesktop", "Vesktop");
        let firefox = app("firefox-bin", "Firefox");
        let spotify = app("/opt/spotify/spotify", "spotify");

        // All keeps everything.
        assert!(classify(&cs2, &all, None).is_some());
        assert!(classify(&discord, &all, None).is_some());
        assert!(classify(&vesktop, &all, None).is_some());
        assert!(classify(&firefox, &all, None).is_some());
        assert!(classify(&spotify, &all, None).is_some());

        // GameAndVoice keeps game and voice, drops browsers & music/media.
        assert!(classify(&cs2, &gv, None).is_some());
        assert!(classify(&discord, &gv, None).is_some());
        assert!(classify(&vesktop, &gv, None).is_some());
        assert_eq!(classify(&firefox, &gv, None), None);
        assert_eq!(classify(&spotify, &gv, None), None);

        // GameOnly keeps game, drops voice, browsers & music/media.
        assert!(classify(&cs2, &game, None).is_some());
        assert_eq!(classify(&discord, &game, None), None);
        assert_eq!(classify(&vesktop, &game, None), None);
        assert_eq!(classify(&firefox, &game, None), None);
        assert_eq!(classify(&spotify, &game, None), None);
    }

    #[test]
    fn single_track_routes_to_desktop_and_mic_with_one_all_track() {
        let r = RoutingRules {
            split: false,
            mic: true,
            single_track: true,
            ..RoutingRules::default()
        };
        assert_eq!(r.tracks(), vec![Track::All]);
        assert_eq!(classify(&app("cs2", "cs2"), &r, None), Some(Track::Desktop));
        assert_eq!(classify(&source(true), &r, None), Some(Track::Mic));
        assert_eq!(classify(&source(false), &r, None), None);
    }
}
