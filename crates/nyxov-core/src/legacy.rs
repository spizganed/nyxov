//! One-time move from the 0.1.0 names (`revry`) to Nyxov. Only renames,
//! never deletes. A target that exists stays as it is, and so does the
//! old path.

use std::path::Path;

use crate::{config, ipc};

/// Run at startup, before the config and the log are opened. Returns the
/// failures; the caller logs them once the logger runs.
pub fn migrate() -> Vec<String> {
    let mut fails = Vec::new();
    // The old daemon holds its files (on Windows its folder): stop it first.
    let socket = ipc::socket_path_named("revry");
    // A stale socket file (nobody listens) is no failure.
    if socket.exists()
        && let Err(e) = ipc::stop_outdated(&socket)
        && e.kind() != std::io::ErrorKind::ConnectionRefused
    {
        fails.push(format!("old daemon: {e}"));
    }
    let config_path = config::config_path();
    rename_dirs(&config_path, &config::state_dir(), &mut fails);
    rename_clips(
        &config_path,
        &config::Config::default().resolved_save_dir(),
        &mut fails,
    );
    fails
}

fn rename(old: &Path, new: &Path, fails: &mut Vec<String>) {
    if old.exists()
        && !new.exists()
        && let Err(e) = std::fs::rename(old, new)
    {
        fails.push(format!("{}: {e}", old.display()));
    }
}

/// `revry` -> `nyxov` next to the config folder and the state folder.
/// A folder with another name (the `NYXOV_STATE_DIR` override) stays.
fn rename_dirs(config_path: &Path, state_dir: &Path, fails: &mut Vec<String>) {
    for new in [config_path.parent(), Some(state_dir)]
        .into_iter()
        .flatten()
    {
        if new.file_name().is_some_and(|n| n == "nyxov") {
            rename(&new.with_file_name("revry"), new, fails);
        }
    }
}

/// The old default clip folder `Revry` -> `Nyxov`, only when no config
/// names a clip folder (an old `config.toml` points at its own).
fn rename_clips(config_path: &Path, new: &Path, fails: &mut Vec<String>) {
    if !config_path.exists() {
        rename(&new.with_file_name("Revry"), new, fails);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs_move_once_and_never_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let (cfg, state) = (t.path().join("cfg"), t.path().join("state"));
        for base in [&cfg, &state] {
            std::fs::create_dir_all(base.join("revry")).unwrap();
            std::fs::write(base.join("revry/f"), "old").unwrap();
        }
        let mut fails = Vec::new();
        let cfg_toml = cfg.join("nyxov/config.toml");
        rename_dirs(&cfg_toml, &state.join("nyxov"), &mut fails);
        assert!(fails.is_empty());
        assert_eq!(std::fs::read(cfg.join("nyxov/f")).unwrap(), b"old");
        assert!(!state.join("revry").exists() && state.join("nyxov/f").exists());
        // Idempotent, and an existing target keeps both folders.
        std::fs::create_dir_all(cfg.join("revry")).unwrap();
        rename_dirs(&cfg_toml, &state.join("nyxov"), &mut fails);
        assert!(cfg.join("revry").exists() && cfg.join("nyxov/f").exists());
        assert!(fails.is_empty());
    }

    #[test]
    fn a_state_override_with_another_name_stays() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("revry")).unwrap();
        let mut fails = Vec::new();
        rename_dirs(
            &t.path().join("x/config.toml"),
            &t.path().join("st"),
            &mut fails,
        );
        assert!(t.path().join("revry").exists() && fails.is_empty());
    }

    #[test]
    fn clips_move_only_without_a_config() {
        let t = tempfile::tempdir().unwrap();
        let new = t.path().join("Videos/Nyxov");
        std::fs::create_dir_all(t.path().join("Videos/Revry")).unwrap();
        let cfg = t.path().join("config.toml");
        std::fs::write(&cfg, "").unwrap();
        let mut fails = Vec::new();
        rename_clips(&cfg, &new, &mut fails);
        assert!(!new.exists());
        std::fs::remove_file(&cfg).unwrap();
        rename_clips(&cfg, &new, &mut fails);
        assert!(new.exists() && !t.path().join("Videos/Revry").exists());
        assert!(fails.is_empty());
    }
}
