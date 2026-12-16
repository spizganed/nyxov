//! Undo the AppImage runtime's changes to the environment.
//!
//! AppRun puts the image's own folders in front of `LD_LIBRARY_PATH`,
//! `PATH` and other lists. Every child process (ffmpeg, a file manager)
//! inherits them, loads the bundled libraries instead of its own, and
//! crashes. Revry's binaries find their libraries through RUNPATH, so they
//! do not need these entries.

/// The lists that AppRun changes.
const VARS: [&str; 10] = [
    "LD_LIBRARY_PATH",
    "PATH",
    "XDG_DATA_DIRS",
    "GSETTINGS_SCHEMA_DIR",
    "QT_PLUGIN_PATH",
    "PYTHONPATH",
    "PYTHONHOME",
    "PERLLIB",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
];

/// `value` without the entries in `appdir` and without empty entries (an
/// empty entry means the current folder). `None` when nothing is left.
fn strip(value: &str, appdir: &str) -> Option<String> {
    let kept: Vec<&str> = value
        .split(':')
        .filter(|e| !e.is_empty() && !e.starts_with(appdir))
        .collect();
    (!kept.is_empty()).then(|| kept.join(":"))
}

/// Remove the AppImage entries from the environment of this process. Does
/// nothing outside an AppImage.
///
/// # Safety
///
/// Call it first in `main`, before any thread starts.
pub unsafe fn restore_host_env() {
    if std::env::var_os("APPIMAGE").is_none() {
        return;
    }
    let Some(appdir) = std::env::var("APPDIR").ok().filter(|d| d.len() > 1) else {
        return;
    };
    for var in VARS {
        let Ok(value) = std::env::var(var) else {
            continue;
        };
        // SAFETY: the caller runs this before any thread starts.
        unsafe {
            match strip(&value, &appdir) {
                Some(v) => std::env::set_var(var, v),
                None => std::env::remove_var(var),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::strip;

    const DIR: &str = "/tmp/.mount_Revry.ab12";

    #[test]
    fn drops_the_image_entries_and_keeps_the_host_ones() {
        let path = format!("{DIR}/usr/bin/:{DIR}/bin/:/usr/local/bin:/usr/bin");
        assert_eq!(
            strip(&path, DIR).as_deref(),
            Some("/usr/local/bin:/usr/bin")
        );
    }

    #[test]
    fn a_list_of_only_image_entries_goes_away() {
        // AppRun leaves a trailing empty entry when the variable was unset.
        let ld = format!("{DIR}/usr/lib/:{DIR}/lib/:");
        assert_eq!(strip(&ld, DIR), None);
        assert_eq!(strip(&format!("{DIR}/usr/"), DIR), None);
    }
}
