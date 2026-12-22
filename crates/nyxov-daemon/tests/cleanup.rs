//! "Delete old clips" from a real save to a Trash of its own. One test in a
//! file of its own: it sets variables of the process.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

use nyxov_core::Config;
use nyxov_daemon::pipeline::SyntheticVideo;
use nyxov_daemon::{Daemon, Options, cleanup, spawn_controller};

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_str().unwrap().to_string()
}

fn make_old(p: &Path) {
    let old = SystemTime::now() - Duration::from_secs(90 * 24 * 3600);
    let file = std::fs::File::options().write(true).open(p).unwrap();
    file.set_modified(old).unwrap();
}

/// An old copy of `clip` with a clip name of its own.
fn copy(clip: &Path, second: u32) -> PathBuf {
    let to = clip.with_file_name(format!("Nyxov_2026-03-07_09-05-{second:02}.mp4"));
    std::fs::copy(clip, &to).unwrap();
    make_old(&to);
    to
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_save_moves_old_clips_to_the_trash_and_nothing_else() {
    // Beside the Trash of this test: a clip moves, it is not copied.
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (data, config_home) = (tmp.path().join("data"), tmp.path().join("config"));
    // SAFETY: the only test of this process, before it starts a thread.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_CONFIG_HOME", &config_home);
    }
    let ui = nyxov_core::config::ui_path();
    assert!(ui.starts_with(tmp.path()));
    std::fs::create_dir_all(ui.parent().unwrap()).unwrap();
    let star = |paths: &[&PathBuf]| {
        let names: Vec<_> = paths.iter().map(|p| name(p)).collect();
        std::fs::write(&ui, format!("starred = {names:?}")).unwrap();
    };

    let config = Config {
        save_dir: tmp.path().join("clips"),
        save_cue: false,
        auto_delete: true,
        auto_delete_days: Some(1),
        ..Config::default()
    };
    let live = config.live();
    let opts = Options {
        config,
        synthetic: Some(SyntheticVideo::default()),
        buffer_seconds: Some(3),
        desktop: false,
        job_exe: None,
    };
    let daemon = Daemon::new(&opts, Arc::new(AtomicBool::new(false)));
    let controller = spawn_controller(&daemon).unwrap();
    daemon.start_recording().unwrap();
    wait("a recording", || daemon.status().recording_path.is_some());
    let mut clip = None;
    wait("a clip", || {
        clip = daemon.clip().ok();
        clip.is_some()
    });
    let clip = clip.unwrap();
    daemon.stop_recording();
    let recording = daemon.status().recording_path.unwrap();
    make_old(&recording);
    let old = copy(&clip, 1);
    let starred = copy(&clip, 2);
    let open = copy(&clip, 3);
    let reader = std::fs::File::open(&open).unwrap();
    star(&[&starred]);

    let new = daemon.clip().unwrap();
    // The copies are new on this disk, whatever their modified time says.
    std::thread::sleep(Duration::from_millis(500));
    assert!(old.exists());
    // The system clock jumps two days: also the clips of this process look
    // old now. A call during the run of the save does nothing.
    let later = SystemTime::now() + Duration::from_secs(2 * 24 * 3600);
    wait("the old clip goes", || {
        daemon.clean_up(later);
        !old.exists()
    });
    // Waits for the run.
    daemon.shutdown();
    controller.join().unwrap();
    let trashed: Vec<_> = std::fs::read_dir(data.join("Trash/files"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(trashed, [name(&old).as_str()]);
    for stays in [&clip, &recording, &starred, &open, &new] {
        assert!(stays.exists(), "{}", stays.display());
    }

    // The run alone, with a delete function of the test.
    let (first, second) = (copy(&clip, 4), copy(&clip, 5));
    let gone = RefCell::new(Vec::new());
    // The second clip gets its star while the first is deleted.
    let delete = |p: &Path| {
        star(&[&starred, &second]);
        gone.borrow_mut().push(name(p));
        std::fs::remove_file(p).map_err(|e| e.to_string())
    };
    let recent = [clip.clone(), new.clone()];
    let mut seen = cleanup::Seen::new();
    let mut run = |go_on: bool, own: &Path, delete: &dyn Fn(&Path) -> Result<(), String>| {
        let go_on = || go_on;
        let r = cleanup::run(&live, own, &mut seen, &recent, later, &go_on, delete);
        (r, seen.len())
    };
    // Told to stop: no file is read, nothing is remembered.
    assert_eq!(run(false, &ui, &delete), (Ok(()), 0));
    // A second star list, of the daemon itself.
    let other = tmp.path().join("other.toml");
    std::fs::write(&other, "starred = []").unwrap();
    assert!(run(true, &other, &delete).0.is_err());
    std::fs::remove_file(&other).unwrap();
    assert!(first.exists());
    // Without that file only the one of the UI counts.
    run(true, &other, &delete).0.unwrap();
    assert_eq!(*gone.borrow(), [name(&first)]);
    assert!(clip.exists() && new.exists());

    // A file that cannot be checked stays, and the next one goes. The run
    // remembers its tag, so it is still in the plan.
    drop(reader);
    let next = copy(&clip, 6);
    star(&[&starred]);
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        for p in [&open, &second] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let plain = |p: &Path| {
            gone.borrow_mut().push(name(p));
            std::fs::remove_file(p).map_err(|e| e.to_string())
        };
        run(true, &ui, &plain).0.unwrap();
        assert_eq!(*gone.borrow(), [name(&first), name(&next)]);
        for p in [&open, &second] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    // A Trash that fails, stars that do not parse or are gone.
    let count = gone.borrow().len();
    assert!(run(true, &ui, &|_| Err("no Trash".into())).0.is_err());
    std::fs::write(&ui, "starred = [").unwrap();
    assert!(run(true, &ui, &delete).0.is_err());
    std::fs::remove_file(&ui).unwrap();
    assert!(run(true, &ui, &delete).0.is_err());
    assert_eq!(gone.borrow().len(), count);
    assert!(open.exists() && second.exists() && recording.exists());
}
