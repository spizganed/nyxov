use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use clap::{Parser, Subcommand};
use nyxov_core::ipc::{self, IpcStream, RecordAction, Request, Response};

#[cfg(target_os = "linux")]
mod direct;
mod doctor;

/// The daemon reads each request at once.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(name = "nyxov", version, about = "Control the Nyxov daemon")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
enum Cmd {
    /// Save the replay buffer to a clip
    Clip {
        /// Save only the last seconds (all of the buffer if it holds less)
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u32).range(1..))]
        last: Option<u32>,
    },
    /// Show the daemon status
    Status,
    /// Pause the replay buffer
    Pause,
    /// Resume the replay buffer
    Resume,
    /// Pause the replay buffer if it runs, else resume it
    Toggle,
    /// Record to a file until stopped (full match recording)
    Record {
        #[arg(value_enum)]
        action: RecordArg,
    },
    /// Mark this moment in the running full recording
    Marker,
    /// Shrink a clip file to a target size (the daemon runs the job)
    Shrink {
        /// The clip to shrink
        file: PathBuf,
        /// Largest output size in MB
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        target: u32,
    },
    /// Play a save sound preset once: chime, soft_pop, click, broadcast, retro
    Chime {
        #[arg(default_value = "chime")]
        preset: String,
    },
    /// Stop the daemon and wait until it is gone
    Quit,
    /// Print a paste-ready system and environment report
    Doctor {
        /// Add logs, config, GPU load and the newest clip for a bug report
        #[arg(long)]
        report: bool,
        /// Test the video encoders of the GPU (about a minute)
        #[arg(long, conflicts_with_all = ["report", "stdout"])]
        test: bool,
        /// With --report: print to the terminal instead of writing a file
        #[arg(long, requires = "report")]
        stdout: bool,
    },
    /// Let Nyxov read the screen without the desktop (needs sudo). Programs
    /// you run can then read your screen without asking, too
    #[cfg(target_os = "linux")]
    SetupDirectCapture,
    /// Undo setup-direct-capture (needs sudo)
    #[cfg(target_os = "linux")]
    RemoveDirectCapture,
    /// Run the daemon in this process (replaces `nyxov`)
    Daemon,
    /// Open the GUI
    Ui,
}

/// What `nyxov record` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum RecordArg {
    Start,
    Stop,
    Toggle,
}

fn main() -> ExitCode {
    // SAFETY: no thread runs yet.
    unsafe { nyxov_core::appimage::restore_host_env() };
    match run(Cli::parse().command.unwrap_or(Cmd::Ui)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("nyxov: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: Cmd) -> Result<(), String> {
    let req = match cmd {
        Cmd::Ui => return spawn_ui(),
        Cmd::Daemon => return exec_daemon(),
        #[cfg(target_os = "linux")]
        Cmd::SetupDirectCapture => return direct::setup(),
        #[cfg(target_os = "linux")]
        Cmd::RemoveDirectCapture => return direct::remove(),
        Cmd::Doctor {
            report: true,
            stdout,
            ..
        } => return doctor::run_full(stdout),
        Cmd::Doctor { test: true, .. } => return doctor::run_test(&daemon_program()),
        Cmd::Doctor { .. } => return doctor::run(),
        Cmd::Quit => return quit(&ipc::socket_path()),
        Cmd::Clip { last } => last.map_or(Request::Clip, Request::ClipLast),
        Cmd::Status => Request::Status,
        Cmd::Pause => Request::Pause,
        Cmd::Resume => Request::Resume,
        Cmd::Toggle => Request::Toggle,
        Cmd::Chime { preset } => {
            Request::PreviewCue(nyxov_core::CueSound::from_name(&preset).ok_or_else(|| {
                let names: Vec<_> = nyxov_core::CueSound::ALL.map(|s| s.name()).into();
                format!("unknown sound {preset:?}; pick one of {}", names.join(", "))
            })?)
        }
        Cmd::Record { action } => Request::Record(match action {
            RecordArg::Start => RecordAction::Start,
            RecordArg::Stop => RecordAction::Stop,
            RecordArg::Toggle => RecordAction::Toggle,
        }),
        Cmd::Marker => Request::Marker,
        Cmd::Shrink { file, target } if fits(&file, target) => {
            // As in the app. A second encode would only cost quality and
            // can make the file bigger.
            eprintln!("nyxov: the clip is already under {target} MB, nothing to do");
            println!("{}", file.display());
            return Ok(());
        }
        Cmd::Shrink { file, target } => Request::Shrink {
            // The daemon has its own working directory.
            input: std::path::absolute(&file).map_err(|e| format!("{}: {e}", file.display()))?,
            target_mb: target,
            edit: Default::default(),
        },
    };
    let answer = send(&req)?;
    end_on_closed_pipe();
    match answer {
        Response::Ok => Ok(()),
        Response::Status(s) => {
            println!("buffering: {}", s.buffering);
            println!("paused: {}", s.paused);
            println!("halted: {}", s.halted);
            println!("buffer_seconds: {}", s.buffer_seconds);
            println!("capped: {}", s.capped);
            println!("retained_seconds: {}", s.retained_seconds);
            println!("drops: {}", s.drops);
            println!("recording: {}", s.recording);
            if s.recording {
                println!("recording_seconds: {}", s.recording_seconds);
            }
            if let Some(p) = &s.recording_path {
                println!("recording_path: {}", p.display());
            }
            match s.direct_capture {
                ipc::DirectCapture::Off => {}
                ipc::DirectCapture::Portal(why) => {
                    println!("direct_capture: portal, {}", why.text());
                }
                state => println!("direct_capture: {}", format!("{state:?}").to_lowercase()),
            }
            if let Some(hint) = &s.hotkey_hint {
                println!("note: {hint}");
            }
            Ok(())
        }
        Response::Clip(path) | Response::Shrunk(path) => {
            println!("{}", path.display());
            Ok(())
        }
        Response::Error(e) => Err(format!("daemon error: {e}")),
        Response::Info(_) | Response::Progress(_) => {
            Err("unexpected answer from the daemon".into())
        }
    }
}

/// From here on, output into a closed pipe (`nyxov status | head -1`) ends
/// the program without a panic. Not before: a write to a socket of a daemon
/// that is gone must stay an error.
fn end_on_closed_pipe() {
    // SAFETY: the default action of a signal, no handler.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL)
    };
}

/// True for a file of at most `target` MB (10^6 bytes). A missing file is
/// the daemon's error.
fn fits(file: &Path, target: u32) -> bool {
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= u64::from(target) * 1_000_000)
}

fn send(req: &Request) -> Result<Response, String> {
    send_to(&ipc::socket_path(), req, ipc::reply_timeout(req))
}

/// Send `req` to the daemon on `path` and wait at most `timeout` for the
/// answer (`None`: no limit).
fn send_to(path: &Path, req: &Request, timeout: Option<Duration>) -> Result<Response, String> {
    let mut stream = IpcStream::connect(path).map_err(|e| {
        format!(
            "daemon is not running (cannot connect to {}: {e}). Start `nyxov-daemon`.",
            path.display()
        )
    })?;
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .and_then(|()| stream.set_read_timeout(timeout))
        .map_err(|e| format!("socket: {e}"))?;
    ipc::write_frame(&mut stream, req).map_err(|e| format!("send failed: {e}"))?;
    loop {
        let resp: Response = ipc::read_frame(&mut stream).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => format!(
                "the daemon did not answer in {} s",
                timeout.unwrap_or_default().as_secs()
            ),
            _ => format!("read failed: {e}"),
        })?;
        if !matches!(resp, Response::Progress(_)) {
            return Ok(resp);
        }
    }
}

/// Ask the daemon to stop and wait up to 10 s until it no longer answers.
/// No daemon running is success.
fn quit(path: &Path) -> Result<(), String> {
    if IpcStream::connect(path).is_err() {
        return Ok(());
    }
    // The daemon may close the socket before it answers: only an error
    // answer fails.
    if let Ok(Response::Error(e)) = send_to(path, &Request::Shutdown, Some(Duration::from_secs(10)))
    {
        return Err(format!("daemon error: {e}"));
    }
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while IpcStream::connect(path).is_ok() {
        if std::time::Instant::now() >= until {
            return Err("the daemon did not stop in 10 s".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// `nyxov-daemon`: the one next to this binary, else from `PATH`.
fn daemon_program() -> PathBuf {
    #[cfg(windows)]
    const DAEMON_BIN: &str = "nyxov-daemon.exe";
    #[cfg(not(windows))]
    const DAEMON_BIN: &str = "nyxov-daemon";

    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(DAEMON_BIN)))
        .filter(|path| path.exists())
        .unwrap_or_else(|| DAEMON_BIN.into())
}

/// Replace this process with [`daemon_program`]. Inside an AppImage the
/// daemon then runs from the mount of this process.
fn exec_daemon() -> Result<(), String> {
    let program = daemon_program();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(&program).exec();
        Err(format!("cannot start {}: {err}", program.display()))
    }
    #[cfg(not(unix))]
    {
        let status = Command::new(&program)
            .status()
            .map_err(|err| format!("cannot start {}: {err}", program.display()))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{} exited with {status}", program.display()))
        }
    }
}

fn spawn_ui() -> Result<(), String> {
    #[cfg(windows)]
    const UI_BIN: &str = "nyxov-ui.exe";
    #[cfg(not(windows))]
    const UI_BIN: &str = "nyxov-ui";

    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(UI_BIN)))
        .filter(|path| path.exists());
    let program = sibling.unwrap_or_else(|| UI_BIN.into());
    Command::new(&program)
        .spawn()
        .map(drop)
        .map_err(|e| format!("cannot start {}: {e}", program.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxov_core::ipc::IpcListener;
    use std::time::Instant;

    #[test]
    fn a_daemon_that_does_not_answer_times_out() {
        let path = std::env::temp_dir().join(format!("nyxov-cli-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = IpcListener::bind(&path).unwrap();
        // The daemon takes the request and never answers.
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let _: Request = ipc::read_frame(&mut s).unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = Instant::now();
        let err = send_to(&path, &Request::Status, Some(Duration::from_millis(200))).unwrap_err();
        assert!(err.contains("did not answer"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_clip_under_the_target_is_left_alone() {
        let path = std::env::temp_dir().join(format!("nyxov-cli-fits-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(5_000_000).unwrap();
        assert!(fits(&path, 5) && !fits(&path, 4));
        std::fs::remove_file(&path).unwrap();
        assert!(!fits(&path, 5), "no file");
    }

    #[test]
    fn no_subcommand_defaults_to_ui() {
        let cli = Cli::try_parse_from(["nyxov"]).unwrap();
        assert_eq!(cli.command, None);
        assert_eq!(cli.command.unwrap_or(Cmd::Ui), Cmd::Ui);

        let doctor = Cli::try_parse_from(["nyxov", "doctor"]).unwrap();
        assert_eq!(
            doctor.command,
            Some(Cmd::Doctor {
                report: false,
                test: false,
                stdout: false
            })
        );
        let full = Cli::try_parse_from(["nyxov", "doctor", "--report"]).unwrap();
        assert_eq!(
            full.command,
            Some(Cmd::Doctor {
                report: true,
                test: false,
                stdout: false
            })
        );
        let out = Cli::try_parse_from(["nyxov", "doctor", "--report", "--stdout"]).unwrap();
        assert_eq!(
            out.command,
            Some(Cmd::Doctor {
                report: true,
                test: false,
                stdout: true
            })
        );
        assert!(Cli::try_parse_from(["nyxov", "doctor", "--stdout"]).is_err());
        let test = Cli::try_parse_from(["nyxov", "doctor", "--test"]).unwrap();
        assert_eq!(
            test.command,
            Some(Cmd::Doctor {
                report: false,
                test: true,
                stdout: false
            })
        );
        for bad in ["--report", "--stdout"] {
            assert!(Cli::try_parse_from(["nyxov", "doctor", "--test", bad]).is_err());
        }
        let daemon = Cli::try_parse_from(["nyxov", "daemon"]).unwrap();
        assert_eq!(daemon.command, Some(Cmd::Daemon));
        #[cfg(target_os = "linux")]
        for (arg, command) in [
            ("setup-direct-capture", Cmd::SetupDirectCapture),
            ("remove-direct-capture", Cmd::RemoveDirectCapture),
        ] {
            let cli = Cli::try_parse_from(["nyxov", arg]).unwrap();
            assert_eq!(cli.command, Some(command));
        }
        let toggle = Cli::try_parse_from(["nyxov", "toggle"]).unwrap();
        assert_eq!(toggle.command, Some(Cmd::Toggle));
        for (arg, action) in [
            ("start", RecordArg::Start),
            ("stop", RecordArg::Stop),
            ("toggle", RecordArg::Toggle),
        ] {
            let cli = Cli::try_parse_from(["nyxov", "record", arg]).unwrap();
            assert_eq!(cli.command, Some(Cmd::Record { action }));
        }
        assert!(Cli::try_parse_from(["nyxov", "record"]).is_err());
        let marker = Cli::try_parse_from(["nyxov", "marker"]).unwrap();
        assert_eq!(marker.command, Some(Cmd::Marker));
        let clip = Cli::try_parse_from(["nyxov", "clip"]).unwrap();
        assert_eq!(clip.command, Some(Cmd::Clip { last: None }));
        let last = Cli::try_parse_from(["nyxov", "clip", "--last", "30"]).unwrap();
        assert_eq!(last.command, Some(Cmd::Clip { last: Some(30) }));
        for bad in ["0", "-5", "1.5", "abc", "", "4294967296"] {
            let arg = format!("--last={bad}");
            assert!(
                Cli::try_parse_from(["nyxov", "clip", &arg]).is_err(),
                "{bad:?}"
            );
        }
        assert!(Cli::try_parse_from(["nyxov", "clip", "--last"]).is_err());
        let chime = Cli::try_parse_from(["nyxov", "chime", "retro"]).unwrap();
        assert_eq!(
            chime.command,
            Some(Cmd::Chime {
                preset: "retro".into()
            })
        );
        assert!(
            run(Cmd::Chime {
                preset: "airhorn".into()
            })
            .unwrap_err()
            .contains("soft_pop")
        );
    }
}
