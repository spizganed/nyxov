#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::Parser;
use nyxov_core::i18n::{t, tf};
use nyxov_core::{Config, ipc};
use nyxov_daemon::pipeline::SyntheticVideo;
use nyxov_daemon::{Daemon, Options, bind, run};

/// The exit code for a config that does not load (`EX_CONFIG` of
/// sysexits.h). Not used under systemd, see [`run_by_systemd`].
const EX_CONFIG: u8 = 78;

#[derive(Parser)]
#[command(name = "nyxov-daemon", version, about = "Nyxov replay buffer daemon")]
struct Args {
    /// Use a synthetic test pattern, sine audio and libx264 (development)
    #[arg(long)]
    synthetic: bool,
    /// Config file (default: $XDG_CONFIG_HOME/nyxov/config.toml)
    #[arg(long)]
    config: Option<PathBuf>,
    /// Socket path (default: $XDG_RUNTIME_DIR/nyxov/daemon.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Replay length in seconds (overrides the config)
    #[arg(long)]
    buffer_seconds: Option<u32>,
    /// Do not start the tray and the hotkeys
    #[arg(long)]
    headless: bool,
    /// Run one Shrink job for the parent daemon (internal)
    #[arg(long = "shrink-job", hide = true)]
    shrink_job: bool,
    /// Play a save sound once and exit (internal; the UI cue preview).
    /// No value: `chime`.
    #[arg(long = "play-cue", hide = true, num_args = 0..=1, default_missing_value = "chime")]
    play_cue: Option<String>,
    /// Show each on-screen note once and exit (internal, for tests). Uses
    /// the `[overlay]` corner and time, also when it is off.
    #[arg(long = "overlay-test", hide = true)]
    overlay_test: bool,
    /// Probe hardware encoders for one vendor and exit (internal child).
    #[arg(long = "probe-encoder", hide = true)]
    probe_encoder: Option<String>,
    /// Optional PCI ID (`vvvv:dddd`) for `--probe-encoder` (internal).
    #[arg(long = "probe-gpu", hide = true)]
    probe_gpu: Option<String>,
    /// Test the GPU encoders and exit (internal; `nyxov doctor`).
    #[arg(long = "self-test", hide = true)]
    self_test: bool,
    /// Decode a clip, print what is wrong and exit (internal; `nyxov doctor
    /// --test`). It must be at least `--check-seconds` long.
    #[arg(long = "check-file", hide = true)]
    check_file: Option<PathBuf>,
    #[arg(long = "check-seconds", hide = true, default_value_t = 0)]
    check_seconds: u32,
    /// Started by the daemon that just crashed (internal, Windows).
    #[arg(long = "after-crash", hide = true)]
    after_crash: bool,
}

fn main() -> ExitCode {
    nyxov_core::logger::startup_mark("main");
    // SAFETY: no thread runs yet.
    unsafe { nyxov_core::appimage::restore_host_env() };
    let args = Args::parse();
    if let Some(vendor_name) = args.probe_encoder.as_deref() {
        nyxov_core::logger::init("nyxov-daemon");
        return run_probe_child(vendor_name, args.probe_gpu.as_deref());
    }
    if let Some(file) = &args.check_file {
        nyxov_core::logger::init("nyxov-daemon");
        let result = nyxov_encode::filecheck::check(file, args.check_seconds);
        print!("{result}");
        return match result.failed.is_empty() {
            true => ExitCode::SUCCESS,
            false => ExitCode::FAILURE,
        };
    }
    // Only a daemon on the default paths migrates. Shrink jobs and cue
    // players are its children; --config or --socket is a test or dev run.
    let default_run = !args.shrink_job
        && args.play_cue.is_none()
        && !args.overlay_test
        && !args.self_test
        && args.config.is_none()
        && args.socket.is_none();
    let legacy = if default_run {
        nyxov_core::legacy::migrate()
    } else {
        Vec::new()
    };
    // The `[debug]` config table becomes NYXOV_* variables before the
    // logger reads NYXOV_LOG. A bad config is reported by the real load below.
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(nyxov_core::config::config_path);
    if let Ok(c) = Config::load(&config_path) {
        // SAFETY: no thread runs yet.
        unsafe { nyxov_core::debug::apply_config(&c.debug) };
    }
    // SAFETY: no thread runs yet.
    #[cfg(target_os = "linux")]
    unsafe {
        nyxov_core::egl_vendor::nvidia_only()
    };
    nyxov_core::logger::init("nyxov-daemon");
    legacy.iter().for_each(|w| log::warn!("migrate: {w}"));
    set_process_name();
    if args.shrink_job {
        return nyxov_daemon::shrink_job::run_child();
    }
    if let Some(name) = &args.play_cue {
        let Some(sound) = nyxov_core::CueSound::from_name(name) else {
            log::error!("unknown sound {name}");
            return ExitCode::FAILURE;
        };
        nyxov_daemon::cue::play(sound, 50);
        return ExitCode::SUCCESS;
    }
    if args.overlay_test {
        let config = Config::load(&config_path).unwrap_or_default();
        nyxov_daemon::overlay::test(&config.overlay);
        return ExitCode::SUCCESS;
    }
    if args.self_test {
        return run_self_test(&config_path);
    }
    nyxov_core::logger::to_file("nyxov-daemon.log");
    nyxov_core::logger::startup_mark("logger");
    nyxov_core::crash::install("nyxov-daemon");
    log::info!("FFmpeg: libavcodec {}", nyxov_encode::avcodec_version());
    let debug = nyxov_core::debug::active();
    if !debug.is_empty() {
        log::warn!("debug modes: {}", debug.join(" "));
    }
    nyxov_core::i18n::set_language(nyxov_core::i18n::ui_language());
    let config = match Config::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            log::error!("{e}");
            if !args.headless {
                let body = tf("Nothing is being recorded until this is fixed: {0}", &[&e]);
                // At login the notification server can start after Nyxov:
                // about 20 s of tries. One that hangs must not keep the
                // process, so the wait for each try has an end.
                let (tried, wait) = std::sync::mpsc::channel();
                let _ = std::thread::Builder::new()
                    .name("nyxov-warn".into())
                    .spawn(move || {
                        for _ in 0..10 {
                            let shown =
                                nyxov_daemon::cue::notify_warning(t("Capture stopped"), &body);
                            if tried.send(shown).is_err() || shown {
                                return;
                            }
                            std::thread::sleep(Duration::from_secs(2));
                        }
                    });
                while let Ok(false) = wait.recv_timeout(Duration::from_secs(5)) {}
            }
            // A restart cannot fix the config, and `Restart=on-failure` would
            // show the popup every 3 s. A unit file that the user copied can
            // be older than `RestartPreventExitStatus=78`; no unit restarts
            // on 0.
            return if run_by_systemd() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(EX_CONFIG)
            };
        }
    };
    // Before any encoder probe or CUDA init in this process: the driver
    // reads the profile when the CUDA context is created.
    #[cfg(target_os = "linux")]
    nyxov_core::nvidia_profile::apply(config.encode.nvidia_keep_p0);
    // The whole config: capture, audio, hotkey, profile and `[encode]`
    // overrides. It holds no secret.
    log::info!("config: {config:?}");
    let path = args.socket.unwrap_or_else(nyxov_core::ipc::socket_path);
    // The lock lives until exit (or the restart below).
    let mut bound = ipc::lock_instance(&path).and_then(|lock| bind(&path).map(|l| (lock, l)));
    // An older daemon (another protocol version) is stopped, one that crashed
    // is about to end; the same version is a second starter and stays alone.
    if bound
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
        && (args.after_crash || nyxov_core::ipc::stop_outdated(&path).unwrap_or(false))
    {
        log::info!("waiting for the old daemon to end");
        // A crashed one can hang in the GPU driver for a while.
        for _ in 0..if args.after_crash { 300 } else { 20 } {
            bound = ipc::lock_instance(&path).and_then(|lock| bind(&path).map(|l| (lock, l)));
            if bound.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let (instance, listener) = match bound {
        Ok(v) => v,
        // A second starter (systemd unit and autostart entry) is no error.
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            log::info!("{e}; exiting");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            log::error!("cannot bind {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    // Held to the end; dropped before a restart so the new process owns the marker.
    let crash_marker = nyxov_core::crash::begin("nyxov-daemon");
    nyxov_core::logger::allow_rotation();
    #[cfg(not(target_os = "windows"))]
    if default_run {
        // Must run before any portal call so xdg-desktop-portal finds the app ID.
        nyxov_core::launcher::apply_tarball();
    }
    // Linux has systemd for this.
    #[cfg(target_os = "windows")]
    if default_run {
        nyxov_core::crash::restart_with("--after-crash");
    }
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        if let Err(e) = signal_hook::flag::register(sig, Arc::clone(&stop)) {
            log::error!("signal handler: {e}");
            let _ = std::fs::remove_file(&path);
            return ExitCode::FAILURE;
        }
    }
    let opts = Options {
        config,
        synthetic: args.synthetic.then(SyntheticVideo::default),
        buffer_seconds: args.buffer_seconds,
        desktop: !args.headless,
        job_exe: None,
    };
    let daemon = Daemon::new(&opts, stop);
    log::info!(
        "listening on {}, clips go to {}",
        path.display(),
        daemon.save_dir().display()
    );
    nyxov_core::logger::startup_mark("listening");
    run(&listener, &daemon, opts.desktop);
    let _ = std::fs::remove_file(&path);
    log::info!("stopped");
    drop(instance);
    drop(crash_marker);
    if daemon.restart_requested() {
        #[cfg(unix)]
        {
            // Same PID, so a service manager keeps supervising the daemon.
            // Prefer the on-disk binary so a self-update runs the new version.
            use std::os::unix::process::CommandExt;
            let mut args = std::env::args_os();
            let mut cmd = std::process::Command::new(nyxov_daemon::self_exe());
            if let Some(arg0) = args.next() {
                cmd.arg0(arg0);
            }
            let e = cmd.args(args).exec();
            log::error!("restart: cannot start again: {e}");
            return ExitCode::FAILURE;
        }
        #[cfg(not(unix))]
        {
            // This start is no crash: `--after-crash` would wait 30 s for it.
            let args = std::env::args_os().skip(1);
            let args: Vec<_> = args.filter(|a| a != "--after-crash").collect();
            if let Err(e) = std::process::Command::new(nyxov_daemon::self_exe())
                .args(args)
                .spawn()
            {
                log::error!("restart: cannot start again: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

/// True when systemd started this very process. A child process inherits the
/// variable too (a terminal, `INVOCATION_ID` as well), but has another pid.
fn run_by_systemd() -> bool {
    std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|p| p == std::process::id().to_string())
}

/// Set the process name (`comm`) to the base name of `argv[0]`. An exec of
/// `/proc/self/exe` (restart, Shrink job) names the process `exe`, which
/// `pgrep nyxov-daemon` and the service status do not find.
fn set_process_name() {
    #[cfg(target_os = "linux")]
    {
        let Some(arg0) = std::env::args_os().next() else {
            return;
        };
        let path = std::path::PathBuf::from(arg0);
        let Some(name) = path.file_name() else {
            return;
        };
        let Ok(name) = std::ffi::CString::new(name.as_encoded_bytes()) else {
            return;
        };
        // SAFETY: PR_SET_NAME reads a NUL-terminated string; the kernel cuts
        // it to 15 bytes.
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr()) };
    }
}

/// Run the live encoder probe in this isolated child process and print the
/// serialized capabilities to stdout.
fn run_probe_child(vendor_name: &str, gpu: Option<&str>) -> ExitCode {
    let vendor = match vendor_name {
        "nvidia" => nyxov_core::Vendor::Nvidia,
        "amd" => nyxov_core::Vendor::Amd,
        "intel" => nyxov_core::Vendor::Intel,
        _ => return ExitCode::FAILURE,
    };
    if let Some(pci) = gpu.and_then(parse_pci) {
        nyxov_encode::gpu::set_render_gpu(Some(pci));
    }
    if let Some(caps) = nyxov_encode::probe::probe_in_process(vendor) {
        print!("{}", nyxov_encode::probe::format_caps(&caps));
    }
    ExitCode::SUCCESS
}

/// Test the encoders with the GPU and the profile that the recorder would
/// use, and print the result. The exit code is 1 when a check fails.
fn run_self_test(config_path: &std::path::Path) -> ExitCode {
    let config = Config::load(config_path).unwrap_or_else(|e| {
        println!("The config does not load, so this uses the defaults: {e}");
        Config::default()
    });
    let opts = Options {
        config,
        synthetic: None,
        buffer_seconds: None,
        desktop: false,
        job_exe: None,
    };
    let info = nyxov_daemon::pipeline_spec(&opts).1;
    // Without a vendor the profile is the one for the CPU.
    let (Some(gpu), Some(_), Some(profile)) = (&info.gpu, info.vendor, &info.active) else {
        let why = info.profile_error.unwrap_or_default();
        println!("[FAILED] no GPU with a video encoder that Nyxov knows {why}");
        return ExitCode::FAILURE;
    };
    println!("Encoding GPU: {gpu}");
    match nyxov_encode::selftest::run(profile, &mut |line| println!("{line}")) {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

fn parse_pci(s: &str) -> Option<(u16, u16)> {
    let (v, d) = s.split_once(':')?;
    Some((
        u16::from_str_radix(v, 16).ok()?,
        u16::from_str_radix(d, 16).ok()?,
    ))
}
