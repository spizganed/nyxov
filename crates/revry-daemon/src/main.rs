#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::Parser;
use revry_core::Config;
use revry_daemon::pipeline::SyntheticVideo;
use revry_daemon::{Daemon, Options, bind, lock_instance, run};

#[derive(Parser)]
#[command(name = "revry-daemon", version, about = "Revry replay buffer daemon")]
struct Args {
    /// Use a synthetic test pattern, sine audio and libx264 (development)
    #[arg(long)]
    synthetic: bool,
    /// Config file (default: $XDG_CONFIG_HOME/revry/config.toml)
    #[arg(long)]
    config: Option<PathBuf>,
    /// Socket path (default: $XDG_RUNTIME_DIR/revry/daemon.sock)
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
}

fn main() -> ExitCode {
    revry_core::logger::startup_mark("main");
    // SAFETY: no thread runs yet.
    unsafe { revry_core::appimage::restore_host_env() };
    let args = Args::parse();
    // The `[debug]` config table becomes REVRY_* variables before the
    // logger reads REVRY_LOG. A bad config is reported by the real load below.
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(revry_core::config::config_path);
    if let Ok(c) = Config::load(&config_path) {
        // SAFETY: no thread runs yet.
        unsafe { revry_core::debug::apply_config(&c.debug) };
    }
    #[cfg(target_os = "linux")]
    egl_nvidia_only();
    revry_core::logger::init("revry-daemon");
    set_process_name();
    if args.shrink_job {
        return revry_daemon::shrink_job::run_child();
    }
    if let Some(name) = &args.play_cue {
        let Some(sound) = revry_core::CueSound::from_name(name) else {
            log::error!("unknown sound {name}");
            return ExitCode::FAILURE;
        };
        revry_daemon::cue::play(sound, 100);
        return ExitCode::SUCCESS;
    }
    revry_core::logger::to_file("revry-daemon.log");
    revry_core::logger::startup_mark("logger");
    revry_core::crash::install("revry-daemon");
    log::info!("FFmpeg: libavcodec {}", revry_encode::avcodec_version());
    let debug = revry_core::debug::active();
    if !debug.is_empty() {
        log::warn!("debug modes: {}", debug.join(" "));
    }
    revry_core::i18n::set_language(revry_core::i18n::ui_language());
    let config = match Config::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            log::error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    // The whole config: capture, audio, hotkey, profile and `[encode]`
    // overrides. It holds no secret.
    log::info!("config: {config:?}");
    let path = args.socket.unwrap_or_else(revry_core::ipc::socket_path);
    // The lock lives until exit (or the restart below).
    let mut bound = lock_instance(&path).and_then(|lock| bind(&path).map(|l| (lock, l)));
    // An older daemon (another protocol version) is stopped; the same
    // version is a second starter and stays alone.
    if bound
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
        && revry_core::ipc::stop_outdated(&path).unwrap_or(false)
    {
        log::info!("stopped an outdated daemon");
        for _ in 0..20 {
            bound = lock_instance(&path).and_then(|lock| bind(&path).map(|l| (lock, l)));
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
    let crash_marker = revry_core::crash::begin("revry-daemon");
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
    revry_core::logger::startup_mark("listening");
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
            let mut cmd = std::process::Command::new(revry_daemon::self_exe());
            if let Some(arg0) = args.next() {
                cmd.arg0(arg0);
            }
            let e = cmd.args(args).exec();
            log::error!("restart: cannot start again: {e}");
            return ExitCode::FAILURE;
        }
        #[cfg(not(unix))]
        {
            let args: Vec<_> = std::env::args_os().skip(1).collect();
            if let Err(e) = std::process::Command::new(revry_daemon::self_exe())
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

/// Set the process name (`comm`) to the base name of `argv[0]`. An exec of
/// `/proc/self/exe` (restart, Shrink job) names the process `exe`, which
/// `pgrep revry-daemon` and the service status do not find.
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

/// On a PC with only NVIDIA GPUs on the NVIDIA driver, glvnd still loads
/// Mesa's EGL (libgallium and libLLVM, about 7 MB) when the CUDA importer
/// lists EGL devices. Point glvnd at the NVIDIA vendor file only. A PC with
/// another GPU, or a user or Flatpak choice, keeps the default.
#[cfg(target_os = "linux")]
fn egl_nvidia_only() {
    use std::path::Path;
    const VAR: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
    if std::env::var_os(VAR).is_some()
        || std::env::var_os("__EGL_VENDOR_LIBRARY_DIRS").is_some()
        || !Path::new("/sys/module/nvidia").exists()
    {
        return;
    }
    let gpus = revry_core::gpu::probe_system();
    if gpus.is_empty()
        || gpus
            .iter()
            .any(|g| g.vendor() != Some(revry_core::profile::Vendor::Nvidia))
    {
        return;
    }
    let Some(file) = [
        "/etc/glvnd/egl_vendor.d/10_nvidia.json",
        "/usr/share/glvnd/egl_vendor.d/10_nvidia.json",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists()) else {
        return;
    };
    // SAFETY: called from `main` before any thread starts.
    unsafe { std::env::set_var(VAR, file) };
}
