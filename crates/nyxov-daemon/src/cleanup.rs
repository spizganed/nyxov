//! "Delete old clips": move what [`plan`] gives to the Trash. Linux only.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use nyxov_core::LiveSettings;
use nyxov_core::cleanup::{Clip, MAX_PER_RUN, in_use, plan, read_stars, trash_ready};

/// The answer of `saved_clip_game` for each file with its size and time, so
/// a run opens only the files that are new to it.
pub type Seen = HashMap<PathBuf, (u64, SystemTime, Option<String>)>;

/// The stars in `ui_toml`, the file of the UI. The daemon can run with other
/// config folders than the UI: with a second star list in `own`, nobody knows
/// which one counts.
fn stars(ui_toml: &Path, own: &Path) -> Result<BTreeSet<String>, String> {
    let stars = read_stars(ui_toml)?;
    let one = match (ui_toml.canonicalize(), own.canonicalize()) {
        (_, Err(e)) => e.kind() == std::io::ErrorKind::NotFound,
        (Ok(ui), Ok(own)) => ui == own,
        _ => false,
    };
    if one {
        Ok(stars)
    } else {
        let (ui, own) = (ui_toml.display(), own.display());
        Err(format!("two star lists: {ui} and {own}"))
    }
}

/// One run. `own_ui` is the `ui.toml` of this process, `recent` are clips
/// that stay whatever the clock says. `go_on` is asked before each file that
/// is read or deleted, and `delete` moves one file to the Trash. An error of
/// one file skips it, any other ends the run.
pub fn run(
    live: &LiveSettings,
    own_ui: &Path,
    seen: &mut Seen,
    recent: &[PathBuf],
    now: SystemTime,
    go_on: &dyn Fn() -> bool,
    delete: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let Some(cleanup) = &live.cleanup else {
        return Ok(());
    };
    let stars = || stars(&cleanup.ui_toml, own_ui);
    let mut saved_game = |c: &Clip| match seen.get(&c.path) {
        // Fewer clips never give more to delete.
        _ if !go_on() => None,
        Some((bytes, modified, game)) if (*bytes, *modified) == (c.bytes, c.modified) => {
            game.clone()
        }
        _ => {
            let game = nyxov_encode::saved_clip_game(&c.path);
            seen.insert(c.path.clone(), (c.bytes, c.modified, game.clone()));
            game
        }
    };
    let (dir, by_game) = (&live.save_dir, live.organize_by_game);
    let clips = plan(
        dir,
        by_game,
        cleanup.limits,
        &stars()?,
        now,
        MAX_PER_RUN,
        &mut saved_game,
    )?;
    for clip in clips {
        if !go_on() {
            break;
        }
        let path = &clip.path;
        let shown = path.display();
        if recent.contains(path) {
            continue;
        }
        trash_ready(path.parent().unwrap_or(dir))?;
        match in_use(path) {
            Ok(false) => {}
            Ok(true) => {
                log::info!("cleanup: {shown} is open, it stays");
                continue;
            }
            Err(e) => {
                log::warn!("cleanup: cannot check {shown}: {e}; it stays");
                continue;
            }
        }
        let same = path.symlink_metadata().is_ok_and(|m| {
            m.is_file() && m.len() == clip.bytes && m.modified().ok() == Some(clip.modified)
        });
        if !same {
            log::info!("cleanup: {shown} changed, it stays");
            continue;
        }
        // Last, so a star set during the run counts.
        let stars = stars()?;
        if path
            .file_name()
            .is_none_or(|n| stars.contains(n.to_string_lossy().as_ref()))
        {
            continue;
        }
        delete(path).map_err(|e| format!("cannot move {shown} to the Trash: {e}"))?;
        seen.remove(path);
        log::info!("cleanup: moved {shown} to the Trash ({} bytes)", clip.bytes);
    }
    Ok(())
}
