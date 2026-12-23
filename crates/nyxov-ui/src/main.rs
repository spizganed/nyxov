#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use nyxov_ui::AppOptions;

const USAGE: &str = "usage: nyxov-ui [--open <clip>] [--bench <seconds>]
                  [--bench-library <dir>]

  --open <clip>      open a clip at start
  --bench <seconds>  play the opened clip, print player numbers, then quit
  --bench-library <dir>  load <dir> as the library, scroll and search it, print numbers, quit";

fn main() -> ExitCode {
    nyxov_ui::startup_mark("main");
    let main_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    // SAFETY: no thread runs yet.
    unsafe { nyxov_core::appimage::restore_host_env() };
    // An update started this app.
    let after_update = std::env::var_os(nyxov_ui::update::RESTART_ENV);
    // SAFETY: no thread runs yet. The daemon must not inherit it.
    unsafe { std::env::remove_var(nyxov_ui::update::RESTART_ENV) };
    // Moves the 0.1.0 folders before the log file opens in the new one.
    let legacy = nyxov_core::legacy::migrate();
    nyxov_core::logger::init("nyxov-ui");
    nyxov_core::logger::to_file("nyxov-ui.log");
    legacy.iter().for_each(|w| log::warn!("migrate: {w}"));
    nyxov_ui::autostart::apply_legacy();
    nyxov_core::crash::install("nyxov-ui");
    // The tray logs the unix time of the spawn; the logger opens after `main`.
    log::info!("startup: main at unix {main_unix_ms} ms");
    nyxov_ui::startup_mark("logger");
    // Before the window: Wayland takes its icon from this desktop file.
    #[cfg(not(target_os = "windows"))]
    nyxov_ui::autostart::apply_launcher();
    nyxov_ui::startup_mark("launcher");
    let mut opts = AppOptions::from_config();
    opts.start_daemon = after_update.as_ref().is_some_and(|v| v == "1");
    nyxov_ui::startup_mark("options");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--open" => match args.next() {
                Some(path) => opts.open = Some(PathBuf::from(path)),
                None => return usage(),
            },
            "--bench" => match args.next().and_then(|s| s.parse::<u64>().ok()) {
                Some(secs) => opts.bench = Some(Duration::from_secs(secs)),
                None => return usage(),
            },
            "--bench-library" => match args.next() {
                Some(dir) => {
                    opts.save_dir = PathBuf::from(dir);
                    opts.bench_library = true;
                    // Measure only: no daemon, no prefs write, no update check.
                    (opts.background, opts.prefs_path, opts.update_api) = (false, None, None);
                    opts.first_launch = false;
                }
                None => return usage(),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    if opts.bench.is_some() && opts.open.is_none() {
        eprintln!("nyxov-ui: --bench needs --open <clip>");
        return ExitCode::FAILURE;
    }
    let _display_awake = opts.bench.map(|_| {
        nyxov_core::logger::allow_trace_target("gpui_fast_windows::vsync");
        DisplayAwake::keep()
    });
    #[cfg(target_os = "windows")]
    if opts.bench.is_none() && !opts.bench_library && focus_running_instance(after_update.is_some())
    {
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "linux")]
    if opts.bench.is_none() && !opts.bench_library {
        use nyxov_ui::handover::{self, Start};
        match handover::start(&handover::socket_path(), &handover::Message::new(&opts)) {
            Start::First(calls) => opts.handover = Some(calls),
            Start::HandedOver => return ExitCode::SUCCESS,
            Start::Alone => {}
        }
    }
    let _crash_marker = nyxov_core::crash::begin("nyxov-ui");
    nyxov_core::logger::allow_rotation();
    nyxov_ui::run(opts);
    ExitCode::SUCCESS
}

/// Keeps the display awake during `--bench` on Windows so a sleeping monitor
/// does not send `DwmFlush` into its 60 Hz fallback sleep.
struct DisplayAwake;

impl DisplayAwake {
    fn keep() -> Self {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows::Win32::System::Power::{
                ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState,
            };
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
        }
        Self
    }
}

#[cfg(target_os = "windows")]
impl Drop for DisplayAwake {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

/// When another nyxov-ui of this user runs and shows its window, bring it
/// to the front and return true: this process should quit. `--open` is not
/// forwarded.
#[cfg(target_os = "windows")]
fn focus_running_instance(after_update: bool) -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::w;
    // SAFETY: plain Win32 calls with static wide strings. The mutex handle
    // stays open until the process ends.
    unsafe {
        if CreateMutexW(None, false, w!("Local\\io.github.spizganed.Nyxov.ui")).is_err()
            || GetLastError() != ERROR_ALREADY_EXISTS
            // An update started this app; the old one is about to close.
            || after_update
        {
            return false;
        }
        // The other instance may still be opening its window.
        for _ in 0..30 {
            if let Ok(hwnd) = FindWindowW(w!("GpuiFast::Window"), w!("Nyxov")) {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    // No window showed up (the other one hangs or is closing): open ours
    // rather than leave the user with nothing.
    false
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::FAILURE
}
