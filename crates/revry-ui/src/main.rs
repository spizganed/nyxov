#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use revry_ui::AppOptions;

const USAGE: &str = "usage: revry-ui [--open <clip>] [--bench <seconds>]

  --open <clip>      open a clip at start
  --bench <seconds>  play the opened clip, print player numbers, then quit";

fn main() -> ExitCode {
    revry_ui::startup_mark("main");
    // SAFETY: no thread runs yet.
    unsafe { revry_core::appimage::restore_host_env() };
    revry_core::logger::init("revry-ui");
    revry_core::logger::to_file("revry-ui.log");
    revry_core::crash::install("revry-ui");
    revry_ui::startup_mark("logger");
    // Before the window: Wayland takes its icon from this desktop file.
    #[cfg(not(target_os = "windows"))]
    revry_ui::autostart::apply_launcher();
    revry_ui::startup_mark("launcher");
    let mut opts = AppOptions::from_config();
    revry_ui::startup_mark("options");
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
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    if opts.bench.is_some() && opts.open.is_none() {
        eprintln!("revry-ui: --bench needs --open <clip>");
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "windows")]
    if opts.bench.is_none() && focus_running_instance() {
        return ExitCode::SUCCESS;
    }
    let _crash_marker = revry_core::crash::begin("revry-ui");
    revry_ui::run(opts);
    ExitCode::SUCCESS
}

/// When another revry-ui of this user runs and shows its window, bring it
/// to the front and return true: this process should quit. `--open` is not
/// forwarded.
#[cfg(target_os = "windows")]
fn focus_running_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::w;
    // SAFETY: plain Win32 calls with static wide strings. The mutex handle
    // stays open until the process ends.
    unsafe {
        if CreateMutexW(None, false, w!("Local\\dev.revry.Revry.ui")).is_err()
            || GetLastError() != ERROR_ALREADY_EXISTS
        {
            return false;
        }
        // The other instance may still be opening its window.
        for _ in 0..30 {
            if let Ok(hwnd) = FindWindowW(w!("GpuiFast::Window"), w!("Revry")) {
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
