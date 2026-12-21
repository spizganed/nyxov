//! NVIDIA application profile that keeps the GPU in P0 while the daemon's
//! CUDA context lives. Without it the driver drops the GPU to P2 (memory
//! clock 6801 instead of 7000 MHz on an RTX 2060). Only the proprietary
//! driver reads the file, and the rule matches only `nyxov-daemon`.

use std::io;
use std::path::{Path, PathBuf};

/// File name in `~/.nv/nvidia-application-profiles-rc.d/`.
const FILE_NAME: &str = "20-nyxov-cuda-no-stable-perf-limit";
const CONTENT: &str = r#"{
  "profiles": [
    {
      "name": "NyxovCudaNoStablePerfLimit",
      "settings": ["0x166c5e", 0]
    }
  ],
  "rules": [
    {
      "pattern": "nyxov-daemon",
      "profile": "NyxovCudaNoStablePerfLimit"
    }
  ]
}
"#;

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists()
}

fn has_driver() -> bool {
    Path::new("/proc/driver/nvidia/version").exists()
}

fn path_in(home: &Path) -> PathBuf {
    home.join(".nv/nvidia-application-profiles-rc.d")
        .join(FILE_NAME)
}

fn path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| path_in(Path::new(&h)))
}

/// Write the file when missing or different. True when written.
fn write_in(home: &Path) -> io::Result<bool> {
    let file = path_in(home);
    if std::fs::read_to_string(&file).is_ok_and(|c| c == CONTENT) {
        return Ok(false);
    }
    if let Some(dir) = file.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, CONTENT)?;
    Ok(true)
}

/// Remove the file. True when it existed.
fn remove_in(home: &Path) -> io::Result<bool> {
    match std::fs::remove_file(path_in(home)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Install (`enabled`) or remove the profile. Returns `None` when this is
/// not an NVIDIA proprietary driver system or runs in Flatpak, else whether
/// the file changed. Logs errors; never fails startup. Call it before any
/// CUDA init in the process.
pub fn apply(enabled: bool) -> Option<bool> {
    if in_flatpak() || !has_driver() {
        return None;
    }
    let file = path()?;
    let home = file.ancestors().nth(3)?;
    if enabled {
        match write_in(home) {
            Ok(true) => {
                log::info!(
                    "nvidia: app profile keeps the GPU in P0 while Nyxov records ({})",
                    file.display()
                );
                Some(true)
            }
            Ok(false) => Some(false),
            Err(e) => {
                log::warn!("nvidia: cannot write {}: {e}", file.display());
                None
            }
        }
    } else {
        match remove_in(home) {
            Ok(true) => {
                log::info!("nvidia: removed app profile {}", file.display());
                Some(true)
            }
            Ok(false) => Some(false),
            Err(e) => {
                log::warn!("nvidia: cannot remove {}: {e}", file.display());
                None
            }
        }
    }
}

/// `active`, `off`, `not NVIDIA` or `Flatpak`, for `nyxov doctor`.
pub fn status() -> &'static str {
    if in_flatpak() {
        "Flatpak"
    } else if !has_driver() {
        "not NVIDIA"
    } else if path().is_some_and(|p| p.exists()) {
        "active"
    } else {
        "off"
    }
}

/// Remove the file on uninstall.
pub fn remove() {
    let Some(file) = path() else { return };
    if let Some(home) = file.ancestors().nth(3)
        && let Err(e) = remove_in(home)
    {
        log::warn!("nvidia: cannot remove {}: {e}", file.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_once_then_removes() {
        let home = tempfile::tempdir().unwrap();
        assert!(write_in(home.path()).unwrap());
        assert!(!write_in(home.path()).unwrap());
        let file = path_in(home.path());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), CONTENT);
        std::fs::write(&file, "old").unwrap();
        assert!(write_in(home.path()).unwrap());
        assert!(remove_in(home.path()).unwrap());
        assert!(!remove_in(home.path()).unwrap());
    }

    #[test]
    fn content_has_the_setting_and_the_rule() {
        assert!(CONTENT.contains(r#""0x166c5e", 0"#));
        assert!(CONTENT.contains(r#""pattern": "nyxov-daemon""#));
    }
}
