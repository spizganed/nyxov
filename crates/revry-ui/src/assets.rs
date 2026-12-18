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
/// Up and down arrows: the sort of the library.
pub const ARROW_UP_DOWN: &str = "icons/arrow-up-down.svg";
/// Bin: move to the Trash.
pub const TRASH: &str = "icons/trash.svg";

gpui_kit::assets::icon_assets!(
    Extra,
    [
        ArrowUpDown,
        Volume2,
        VolumeX,
        Pencil,
        Trash,
        Scissors,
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
        Save,
        LifeBuoy,
        Wrench,
        CircleQuestionMark
    ]
);

/// Video camera: the Recording settings.
pub const VIDEO: &str = "icons/video.svg";
/// Screen: the Capture settings.
pub const MONITOR: &str = "icons/monitor.svg";
/// Floppy disk: the Saving settings.
pub const SAVE: &str = "icons/save.svg";

/// Life buoy: the Help settings.
pub const LIFE_BUOY: &str = "icons/life-buoy.svg";
/// Wrench: the Setup settings.
pub const WRENCH: &str = "icons/wrench.svg";

/// The `R` mark of Revry as a monochrome shape, so it takes the accent
/// (`svg().path(REVRY_MARK).text_color(..)`).
pub const REVRY_MARK: &str = "icons/revry-mark.svg";

/// The asset source of the app: the `R` mark, the extra icons, then the
/// gpui-kit icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == REVRY_MARK {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/revry-mark.svg"
            ))));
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

    #[test]
    fn serves_the_extra_icons_and_the_kit_icons() {
        for path in [
            VOLUME_ON,
            VOLUME_X,
            PENCIL,
            TRASH,
            ARROW_UP_DOWN,
            SAVE,
            VIDEO,
            MONITOR,
            LIFE_BUOY,
            WRENCH,
            REVRY_MARK,
        ] {
            let bytes = Assets.load(path).unwrap().unwrap();
            assert!(bytes.starts_with(b"<svg"), "{path}");
        }
        for icon in [Lucide::Scissors, Lucide::CircleStop, Lucide::Power] {
            assert!(Assets.load(&icon.path()).unwrap().is_some(), "{icon:?}");
        }
        let kit = gpui_kit::assets::IconName::Close;
        assert!(Assets.load(&kit.path()).unwrap().is_some());
    }
}
