use nyxov_core::ipc::{IpcStream, Request, Response, read_frame, write_frame};
use nyxov_core::{CaptureMode, Config};
use nyxov_daemon::pipeline::SyntheticVideo;
use nyxov_daemon::{Daemon, Options, bind, run};

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

fn call(stream: &mut IpcStream, req: &Request) -> Response {
    write_frame(stream, req).unwrap();
    read_frame(stream).unwrap()
}

fn ffprobe(path: &Path, entries: &str) -> Vec<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", entries])
        .args(["-of", "default=nw=1:nk=1"])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn options(save_dir: &Path, mode: CaptureMode) -> Options {
    Options {
        config: Config {
            save_dir: save_dir.to_path_buf(),
            capture: mode,
            save_cue: false,
            ..Config::default()
        },
        synthetic: Some(SyntheticVideo {
            width: 640,
            height: 360,
            fps: 30,
        }),
        buffer_seconds: Some(3),
        desktop: false,
        job_exe: Some(env!("CARGO_BIN_EXE_nyxov-daemon").into()),
    }
}

/// Full loop on the synthetic source: buffer, clip, probe, pause.
#[test]
fn synthetic_clip_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("run").join("daemon.sock");
    let clips = tmp.path().join("clips");
    let listener = bind(&sock).unwrap();
    let daemon = Daemon::new(
        &options(&clips, CaptureMode::default()),
        Arc::new(AtomicBool::new(false)),
    );
    let server = {
        let d = Arc::clone(&daemon);
        std::thread::spawn(move || run(&listener, &d, false))
    };

    std::thread::sleep(Duration::from_secs(5));
    let mut c = IpcStream::connect(&sock).unwrap();
    let Response::Status(s) = call(&mut c, &Request::Status) else {
        panic!("no status");
    };
    assert!(s.buffering && !s.paused, "{s:?}");
    assert!(s.buffer_seconds >= 3, "{s:?}");

    let path = match call(&mut c, &Request::Clip) {
        Response::Clip(p) => p,
        other => panic!("clip failed: {other:?}"),
    };
    assert!(path.starts_with(&clips));
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with("Nyxov_") && name.ends_with(".mp4"),
        "{name}"
    );
    let codecs = ffprobe(&path, "stream=codec_name");
    // The "All" mix is the first audio track, followed by Mic (per-app tracks
    // are added dynamically when apps play audio).
    assert_eq!(codecs, ["h264", "opus", "opus"]);
    // MP4 keeps a track name as `handler_name` (it drops `title`); the
    // video track has the muxer's own handler name first.
    let titles = ffprobe(&path, "stream_tags=handler_name");
    assert!(
        titles.ends_with(&["All".to_string(), "Mic".to_string()]),
        "{titles:?}"
    );
    let dur: f64 = ffprobe(&path, "format=duration")[0].parse().unwrap();
    // The end is cut to the shorter of audio and video (audio lags the
    // clock by the mixer latency), so a clip can be ~0.1 s under the buffer.
    assert!((2.5..=5.0).contains(&dur), "duration {dur}");

    // A second daemon must not take over a live socket.
    assert!(bind(&sock).is_err());

    assert_eq!(call(&mut c, &Request::Pause), Response::Ok);
    let Response::Status(s) = call(&mut c, &Request::Status) else {
        panic!("no status");
    };
    assert!(s.paused && !s.buffering, "{s:?}");
    // The buffer stays readable while paused.
    let r = call(&mut c, &Request::Clip);
    assert!(matches!(r, Response::Clip(_)), "{r:?}");

    // Resume answers at once; the controller starts the pipeline.
    assert_eq!(call(&mut c, &Request::Resume), Response::Ok);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let s = loop {
        let Response::Status(s) = call(&mut c, &Request::Status) else {
            panic!("no status");
        };
        if s.buffering || std::time::Instant::now() > deadline {
            break s;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!s.paused && s.buffering, "{s:?}");

    // Toggle pauses a running buffer and answers with the new state, then
    // resumes it.
    let Response::Status(s) = call(&mut c, &Request::Toggle) else {
        panic!("no status");
    };
    assert!(s.paused && !s.buffering, "{s:?}");
    let Response::Status(s) = call(&mut c, &Request::Toggle) else {
        panic!("no status");
    };
    assert!(!s.paused, "{s:?}");

    assert_eq!(call(&mut c, &Request::Shutdown), Response::Ok);
    server.join().unwrap();
}

/// Manual mode starts paused; a clip before any content is an error.
#[test]
fn manual_mode_starts_paused() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    daemon.reconcile();
    let s = daemon.status();
    assert!(s.paused && !s.buffering);
    assert!(matches!(
        daemon.handle_request(&Request::Clip),
        Response::Error(_)
    ));
    daemon.shutdown();
}

/// Allowlist mode waits for an app.
#[test]
fn allowlist_waits_for_app() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        &options(
            tmp.path(),
            CaptureMode::Allowlist {
                apps: vec!["no-such-game".into()],
            },
        ),
        Arc::new(AtomicBool::new(false)),
    );
    daemon.reconcile();
    assert!(!daemon.status().buffering);
    daemon.set_wanted(true);
    assert!(daemon.status().buffering);
    daemon.set_wanted(false);
    assert!(!daemon.status().buffering);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn stale_socket_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("daemon.sock");
    // Bind a stream socket but do not listen, then close it. A listener is
    // not safe here: a test that forks at the same time keeps the fd open
    // until exec, so connect can succeed.
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: plain libc calls on a local fd and a zeroed sockaddr_un. The
    // path is shorter than sun_path (tempdir under /tmp).
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        assert!(fd >= 0);
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (d, s) in addr.sun_path.iter_mut().zip(c_path.as_bytes()) {
            *d = *s as libc::c_char;
        }
        let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
        assert_eq!(libc::bind(fd, (&raw const addr).cast(), len), 0);
        libc::close(fd);
    }
    assert!(path.exists());
    bind(&path).unwrap();
}

/// Clips asked for while a save runs share that save: one file.
#[test]
fn concurrent_clips_share_one_file() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::default()),
        Arc::new(AtomicBool::new(false)),
    );
    daemon.reconcile();
    std::thread::sleep(Duration::from_secs(4));
    let jobs: Vec<_> = (0..5)
        .map(|_| {
            let d = Arc::clone(&daemon);
            std::thread::spawn(move || d.clip())
        })
        .collect();
    let paths: Vec<_> = jobs
        .into_iter()
        .map(|j| j.join().unwrap().expect("clip saved"))
        .collect();
    assert!(paths.iter().all(|p| *p == paths[0]), "{paths:?}");
    assert_eq!(dir_names(tmp.path()).len(), 1, "{paths:?}");
    daemon.shutdown();
}

/// Saves of different lengths at the same time: each caller gets a clip of
/// its own length, and equal lengths still share one file.
#[test]
fn concurrent_clips_of_different_lengths_stay_apart() {
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = options(tmp.path(), CaptureMode::default());
    opts.buffer_seconds = Some(10);
    let daemon = Daemon::new(&opts, Arc::new(AtomicBool::new(false)));
    daemon.reconcile();
    std::thread::sleep(Duration::from_secs(8));
    assert!(matches!(
        daemon.handle_request(&Request::ClipLast(0)),
        Response::Error(e) if e.contains("at least 1")
    ));
    let barrier = Arc::new(std::sync::Barrier::new(6));
    let jobs: Vec<_> = [None, Some(2), Some(100), None, Some(2), Some(100)]
        .into_iter()
        .map(|last| {
            let (d, b) = (Arc::clone(&daemon), Arc::clone(&barrier));
            std::thread::spawn(move || {
                b.wait();
                (last, d.clip_last(last).expect("clip saved"))
            })
        })
        .collect();
    for (last, path) in jobs.into_iter().map(|j| j.join().unwrap()) {
        let dur: f64 = ffprobe(&path, "format=duration")[0].parse().unwrap();
        match last {
            // At most one GOP (1 s) longer, and never shorter.
            Some(2) => assert!((2.0..3.5).contains(&dur), "{last:?}: {dur}"),
            // Longer than the buffer: all of it.
            _ => assert!(dur > 5.0, "{last:?}: {dur}"),
        }
    }
    daemon.shutdown();
}

#[test]
fn shrink_rejects_bad_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    let missing = Request::Shrink {
        input: tmp.path().join("none.mkv"),
        target_mb: 10,
        edit: Default::default(),
    };
    assert!(matches!(
        daemon.handle_request(&missing),
        Response::Error(e) if e.contains("not a file")
    ));
    let zero = Request::Shrink {
        input: tmp.path().to_path_buf(),
        target_mb: 0,
        edit: Default::default(),
    };
    assert!(matches!(daemon.handle_request(&zero), Response::Error(_)));
}

fn make_input(path: &Path, size: &str, seconds: &str) {
    let ok = Command::new("ffmpeg")
        // A source filter, not `-f lavfi`: the bundled FFmpeg has no avdevice.
        .args(["-v", "error", "-filter_complex"])
        .arg(format!("testsrc2=size={size}:rate=30"))
        .args([
            "-t",
            seconds,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-y",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg runs")
        .success();
    assert!(ok);
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The Shrink job runs in a child process and writes the output.
#[test]
fn shrink_runs_in_a_child_process() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("in.mp4");
    make_input(&input, "640x360", "3");
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    let Response::Shrunk(out) = daemon.handle_request(&Request::Shrink {
        input: input.clone(),
        target_mb: 1,
        edit: Default::default(),
    }) else {
        panic!("shrink failed");
    };
    assert_eq!(out.file_name().unwrap(), "in_1mb.mp4");
    assert!(std::fs::metadata(&out).unwrap().len() <= 1_000_000);
    assert_eq!(dir_names(tmp.path()), ["in.mp4", "in_1mb.mp4"]);
    // The edit reaches the child: only the kept part is in the output.
    let Response::Shrunk(cut) = daemon.handle_request(&Request::Shrink {
        input: input.clone(),
        target_mb: 1,
        edit: nyxov_core::ipc::ShrinkEdit {
            segments_ns: vec![(500_000_000, 1_500_000_000)],
            tracks: Vec::new(),
            high_efficiency: true,
            ..Default::default()
        },
    }) else {
        panic!("shrink with an edit failed");
    };
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(&cut)
        .output()
        .expect("ffprobe runs");
    let secs: f64 = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse()
        .unwrap();
    assert!((secs - 1.0).abs() < 0.2, "duration {secs}");
    assert_eq!(
        dir_names(tmp.path()),
        ["in.mp4", "in_1mb.mp4", "in_1mb_2.mp4"]
    );
    daemon.shutdown();
}

/// A failed job leaves no output and no temporary file.
#[test]
fn failed_shrink_leaves_no_output_file() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("bad.mkv");
    std::fs::write(&input, b"not a video").unwrap();
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(daemon.shrink(&input, 10, &|| false).is_err());
    assert_eq!(dir_names(tmp.path()), ["bad.mkv"]);
    daemon.shutdown();
}

/// A client that leaves ends the child. No output, no temporary file.
#[test]
fn cancelled_shrink_removes_temp_files() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("long.mp4");
    make_input(&input, "1280x720", "60");
    let daemon = Daemon::new(
        &options(tmp.path(), CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    let start = std::time::Instant::now();
    let gone = || start.elapsed() > Duration::from_secs(2);
    let err = daemon.shrink(&input, 20, &gone).unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(dir_names(tmp.path()), ["long.mp4"]);
    daemon.shutdown();
}

/// Poll the status until `done` holds, at most `secs` seconds.
fn wait_status(
    c: &mut IpcStream,
    secs: u64,
    done: impl Fn(&nyxov_core::ipc::StatusInfo) -> bool,
) -> nyxov_core::ipc::StatusInfo {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let Response::Status(s) = call(c, &Request::Status) else {
            panic!("no status");
        };
        if done(&s) || std::time::Instant::now() > deadline {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn duration(path: &Path) -> f64 {
    ffprobe(path, "format=duration")[0]
        .parse()
        .unwrap_or_else(|e| panic!("{}: no duration (no trailer?): {e}", path.display()))
}

/// Full recording on the synthetic source: the start resumes a paused
/// buffer, the file streams the buffer packets, a pause starts a new
/// file, and a daemon stop finishes the last one.
#[test]
fn synthetic_full_recording() {
    use nyxov_core::ipc::RecordAction;

    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("run").join("daemon.sock");
    let clips = tmp.path().join("clips");
    let listener = bind(&sock).unwrap();
    let daemon = Daemon::new(
        &options(&clips, CaptureMode::Manual),
        Arc::new(AtomicBool::new(false)),
    );
    let server = {
        let d = Arc::clone(&daemon);
        std::thread::spawn(move || run(&listener, &d, false))
    };
    let mut c = IpcStream::connect(&sock).unwrap();
    let mark = |c: &mut IpcStream| call(c, &Request::Marker);
    let chapters = |p: &Path| -> Vec<f64> {
        let starts = ffprobe(p, "chapter=start_time");
        starts.iter().map(|s| s.parse().unwrap()).collect()
    };
    assert!(matches!(mark(&mut c), Response::Error(_)), "none runs");
    let Response::Status(s) = call(&mut c, &Request::Record(RecordAction::Start)) else {
        panic!("no status");
    };
    assert!(s.recording && !s.paused, "{s:?}");
    let s = wait_status(&mut c, 10, |s| s.recording_path.is_some());
    let first = s.recording_path.clone().expect("a file opens");
    assert!(first.starts_with(&clips), "{first:?}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(mark(&mut c), Response::Ok);
    std::thread::sleep(Duration::from_secs(2));

    let Response::Status(s) = call(&mut c, &Request::Record(RecordAction::Toggle)) else {
        panic!("no status");
    };
    assert!(!s.recording && s.recording_seconds == 0, "{s:?}");
    assert_eq!(s.recording_path.as_ref(), Some(&first));
    let codecs = ffprobe(&first, "stream=codec_name");
    assert_eq!(codecs, ["h264", "opus", "opus"]);
    assert_eq!(ffprobe(&first, "stream_tags=title"), ["All", "Mic"]);
    let d = duration(&first);
    assert!((3.0..=8.0).contains(&d), "duration {d}");
    // The mark is about 2 s before the end.
    let marks = chapters(&first);
    assert!(
        marks.len() == 1 && (d - marks[0] - 2.0).abs() < 1.0,
        "{marks:?} of {d}"
    );
    // The buffer runs on after the stop.
    assert!(wait_status(&mut c, 1, |_| true).buffering);

    // A pause ends the file; the recording goes on in a new one.
    call(&mut c, &Request::Record(RecordAction::Start));
    let second = wait_status(&mut c, 10, |s| {
        s.recording_path.as_ref().is_some_and(|p| *p != first)
    })
    .recording_path
    .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(call(&mut c, &Request::Pause), Response::Ok);
    std::thread::sleep(Duration::from_secs(2));
    assert!(duration(&second) > 1.0);
    assert!(chapters(&second).is_empty());
    assert!(matches!(mark(&mut c), Response::Error(_)), "paused");
    assert_eq!(call(&mut c, &Request::Resume), Response::Ok);
    let s = wait_status(&mut c, 10, |s| {
        s.recording_path.as_ref().is_some_and(|p| *p != second)
    });
    assert!(s.recording, "{s:?}");
    let third = s.recording_path.unwrap();
    assert_eq!(mark(&mut c), Response::Ok);
    std::thread::sleep(Duration::from_secs(2));

    // A daemon stop finishes the file.
    assert_eq!(call(&mut c, &Request::Shutdown), Response::Ok);
    server.join().unwrap();
    assert!(duration(&third) > 1.0);
    // It counts from the start of its own file, not of the recording.
    let marks = chapters(&third);
    assert!(marks.len() == 1 && marks[0] < 1.5, "{marks:?}");
    assert_eq!(
        ffprobe(&third, "stream=codec_name"),
        ["h264", "opus", "opus"]
    );
}

#[test]
fn a_config_that_does_not_load_has_its_own_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(&config, "[encode]\ncodec = \"vp9\"\n").unwrap();
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_nyxov-daemon"))
        .args(["--headless", "--config"])
        .arg(&config)
        .env("XDG_STATE_HOME", tmp.path())
        .env("NYXOV_STATE_DIR", tmp.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(78));
}

/// An old unit file restarts the daemon on each failure, so it ends with 0
/// there. A pid that a terminal inherited does not count.
#[cfg(unix)]
#[test]
fn a_config_that_does_not_load_is_no_failure_for_systemd() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(&config, "[encode]\ncodec = \"vp9\"\n").unwrap();
    for (pid, code) in [("$$", 0), ("$PPID", 78)] {
        // `exec` keeps the pid of the shell.
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("SYSTEMD_EXEC_PID={pid} exec \"$0\" \"$@\""))
            .arg(env!("CARGO_BIN_EXE_nyxov-daemon"))
            .args(["--headless", "--config"])
            .arg(&config)
            .env("XDG_STATE_HOME", tmp.path())
            .env("NYXOV_STATE_DIR", tmp.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code), "{pid}");
    }
}

/// The popup of a bad config goes to a session bus that never answers.
#[cfg(target_os = "linux")]
#[test]
fn a_hung_notification_server_does_not_keep_a_failed_start() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(&config, "[encode]\ncodec = \"vp9\"\n").unwrap();
    let bus = tmp.path().join("bus");
    let listener = std::os::unix::net::UnixListener::bind(&bus).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_nyxov-daemon"))
        .arg("--config")
        .arg(&config)
        .env("XDG_STATE_HOME", tmp.path())
        .env("NYXOV_STATE_DIR", tmp.path())
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", bus.display()),
        )
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if std::time::Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the daemon hangs");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(78));
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_ok(), "it did not try the popup");
}
