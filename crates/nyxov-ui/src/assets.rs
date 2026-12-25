//! Assets: the default gpui-kit icons and the Lucide icons of the kit
//! catalog that the default bundle leaves out (ISC licence:
//! `assets/icons/Lucide-ISC.txt`). Use them as `Icon::new(Lucide::X)`.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub use gpui_kit::assets::IconName as Lucide;

/// Speaker with sound waves: a track that plays.
pub const VOLUME_ON: &str = "icons/volume-2.svg";
/// Speaker with a cross: a muted track.
pub const VOLUME_X: &str = "icons/volume-x.svg";
/// Pencil: rename.
pub const PENCIL: &str = "icons/pencil.svg";
/// Bin: move to the Trash.
pub const TRASH: &str = "icons/trash.svg";

gpui_kit::assets::icon_assets!(
    Extra,
    [
        Volume2,
        VolumeX,
        Pencil,
        Trash,
        Scissors,
        Download,
        Gauge,
        CircleStop,
        CircleDot,
        Power,
        Upload,
        Link,
        ArrowRight,
        Clapperboard,
        Share2,
        Video,
        Monitor,
        CircleQuestionMark,
        RotateCcw,
        Repeat,
        Pin,
        Clipboard,
        Save,
        Camera,
        Rewind,
        Wrench,
        AudioLines,
        AudioWaveform,
        Keyboard,
        Command,
        BellRing,
        HeartPulse,
        Gamepad2,
        Headset,
        Mic,
        HardDrive,
        PictureInPicture2,
        AppWindow,
        Zap,
        FastForward,
        Lock,
        Gauge,
        Sparkles,
        Rocket,
        FilePlay,
        SlidersHorizontal,
        Hash,
        Activity,
        Timer,
        Layers,
        KeyRound,
        Split,
        FolderTree,
        CalendarDays,
        Database,
        Clock,
        Bookmark,
        ArrowLeftToLine,
        ArrowRightToLine,
        ChevronsLeft,
        ChevronsRight,
        Move,
        Music,
        SunMoon,
        Paintbrush,
        ZoomIn,
        Languages,
        PanelTop,
        ScrollText,
        ListOrdered,
        LayoutGrid,
        Film,
        CircleMinus,
        ClipboardList,
        Bug,
        EyeOff,
        Crop,
        Droplets,
        PaintBucket,
        RectangleHorizontal,
        CopyPlus,
        Crosshair,
        UnfoldHorizontal,
        Scan,
        Replace,
        FilePlus,
        ListFilter,
        ArrowDownWideNarrow,
        ArrowUpNarrowWide,
        RotateCcwClock
    ]
);

/// Screen: the Pick Running App dialog.
pub const MONITOR: &str = "icons/monitor.svg";

/// The `R` mark of Nyxov as a monochrome shape, so it takes the accent
/// (`svg().path(NYXOV_MARK).text_color(..)`).
pub const NYXOV_MARK: &str = "icons/nyxov-mark.svg";

/// Brand logos from Simple Icons (CC0, `assets/icons/SimpleIcons-CC0.txt`),
/// monochrome so they take the text colour.
pub const BRAND_DISCORD: &str = "icons/brand-discord.svg";
pub const BRAND_GITHUB: &str = "icons/brand-github.svg";
pub const BRAND_KOFI: &str = "icons/brand-kofi.svg";

/// The icon of an upload host: the favicon of its website, by its name.
pub fn host_icon(name: &str) -> SharedString {
    format!("icons/hosts/{}.png", name.replace('.', "").to_lowercase()).into()
}

fn host_png(path: &str) -> Option<&'static [u8]> {
    Some(match path.strip_prefix("icons/hosts/")? {
        "catbox.png" => include_bytes!("../assets/icons/hosts/catbox.png"),
        "gofile.png" => include_bytes!("../assets/icons/hosts/gofile.png"),
        "litterbox.png" => include_bytes!("../assets/icons/hosts/litterbox.png"),
        "pomf.png" => include_bytes!("../assets/icons/hosts/pomf.png"),
        "quax.png" => include_bytes!("../assets/icons/hosts/quax.png"),
        "streamable.png" => include_bytes!("../assets/icons/hosts/streamable.png"),
        "tmpfiles.png" => include_bytes!("../assets/icons/hosts/tmpfiles.png"),
        _ => return None,
    })
}

/// The asset source of the app: the `R` mark, the extra icons, then the
/// gpui-kit icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == NYXOV_MARK {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/nyxov-mark.svg"
            ))));
        }
        let brand: Option<&'static [u8]> = match path {
            BRAND_DISCORD => Some(include_bytes!("../assets/icons/brand-discord.svg")),
            BRAND_GITHUB => Some(include_bytes!("../assets/icons/brand-github.svg")),
            BRAND_KOFI => Some(include_bytes!("../assets/icons/brand-kofi.svg")),
            _ => host_png(path),
        };
        if let Some(bytes) = brand {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        match Extra.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(Extra.list(path)?);
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An icon that is not in the lists above draws nothing.
    #[test]
    fn every_icon_in_the_source_is_in_the_bundle() {
        let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut names = std::collections::BTreeSet::new();
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    names.extend(text.split("Lucide::").skip(1).filter_map(|rest| {
                        let end = rest.find(|c: char| !c.is_ascii_alphanumeric())?;
                        // `Lucide::X` in the docs is a placeholder.
                        (end > 1).then(|| rest[..end].to_string())
                    }));
                }
            }
        }
        assert!(names.len() > 40, "{}", names.len());
        let missing: Vec<_> = names
            .iter()
            .filter(|name| {
                // `Volume2` is `volume-2`.
                let mut file = String::new();
                for c in name.chars() {
                    if (c.is_ascii_uppercase() || c.is_ascii_digit()) && !file.is_empty() {
                        file.push('-');
                    }
                    file.push(c.to_ascii_lowercase());
                }
                let path = format!("icons/{file}.svg");
                !matches!(Assets.load(&path), Ok(Some(_)))
            })
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn serves_the_extra_icons_and_the_kit_icons() {
        for path in [
            VOLUME_ON,
            VOLUME_X,
            PENCIL,
            TRASH,
            MONITOR,
            NYXOV_MARK,
            BRAND_DISCORD,
            BRAND_GITHUB,
            BRAND_KOFI,
        ] {
            let bytes = Assets.load(path).unwrap().unwrap();
            assert!(bytes.starts_with(b"<svg"), "{path}");
        }
        for host in crate::ui::all_hosts(nyxov_cloud::Expiry::Hour1) {
            let bytes = Assets.load(&host_icon(host.name())).unwrap().unwrap();
            assert!(bytes.starts_with(b"\x89PNG"), "{host:?}");
        }
        for icon in [Lucide::Scissors, Lucide::CircleStop, Lucide::Power] {
            assert!(Assets.load(&icon.path()).unwrap().is_some(), "{icon:?}");
        }
        let kit = gpui_kit::assets::IconName::Close;
        assert!(Assets.load(&kit.path()).unwrap().is_some());
    }
}
