//! Opt-in debug switches from environment variables, for performance A/B
//! tests. All are off when the variable is unset. See
//! `local/bench/DEBUG_MODES.md`.

/// The debug variables of the capture and encode pipeline.
const VARS: [&str; 12] = [
    "NYXOV_LOG",
    "NYXOV_NV12",
    "NYXOV_NVENC",
    "NYXOV_OPUS",
    "NYXOV_PRIO",
    "NYXOV_GPU_FRAMES",
    "NYXOV_CAPTURE",
    "NYXOV_VRAM_STEPS",
    "NYXOV_OVERLAY_EXCLUDE",
    "NYXOV_LATE_WAIT",
    "NYXOV_GL_PRIO",
    "NYXOV_VK_COPY",
];

/// The `NYXOV_*` variables that the `[debug]` config table sets. Env wins:
/// the caller skips a name that is already set. `gpu_frames = true` and
/// `nv12 = true` are the defaults and give nothing.
pub fn env_from_config(d: &crate::config::DebugConfig) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut put = |k, v: Option<String>| out.extend(v.map(|v| (k, v)));
    put("NYXOV_CAPTURE", d.capture.clone());
    put(
        "NYXOV_GPU_FRAMES",
        (d.gpu_frames == Some(false)).then(|| "0".into()),
    );
    put("NYXOV_NV12", (d.nv12 == Some(false)).then(|| "0".into()));
    put("NYXOV_NVENC", d.nvenc.clone());
    put("NYXOV_OPUS", d.opus.clone());
    put("NYXOV_PRIO", d.prio.clone());
    put("NYXOV_LOG", d.log_level.clone());
    out
}

/// Copies [`env_from_config`] into the process environment, skipping a
/// variable that is already set.
///
/// # Safety
/// No other thread may read or write the environment.
pub unsafe fn apply_config(d: &crate::config::DebugConfig) {
    for (k, v) in env_from_config(d) {
        if std::env::var_os(k).is_none() {
            // SAFETY: the caller guarantees a single thread.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

/// `NYXOV_VRAM_STEPS=1`: logs `startup: vram-step <name>` once per stage and
/// sleeps 3 s after it, so an outside poller of `nvidia-smi` can attribute
/// VRAM to the stage. `steady` waits until 5 s after `encoder`. Does
/// nothing when unset.
pub fn vram_step(name: &'static str) {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static ON: OnceLock<bool> = OnceLock::new();
    static SEEN: Mutex<Vec<(&str, Instant)>> = Mutex::new(Vec::new());
    if !*ON.get_or_init(|| std::env::var("NYXOV_VRAM_STEPS").is_ok_and(|v| v == "1")) {
        return;
    }
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let ready = |t: &Instant| t.elapsed() >= Duration::from_secs(5);
        if seen.iter().any(|(n, _)| *n == name)
            || (name == "steady" && !seen.iter().any(|(n, t)| *n == "encoder" && ready(t)))
        {
            return;
        }
        seen.push((name, Instant::now()));
    }
    crate::logger::startup_mark(&format!("vram-step {name}"));
    if name != "steady" {
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// `NAME=value` of each debug variable that is set.
pub fn active() -> Vec<String> {
    VARS.iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| format!("{k}={v}")))
        .collect()
}

/// Splits `"a=1, b=2"` into `[("a", "1"), ("b", "2")]`. An entry with no
/// `=` or an empty key is left out with a warning.
pub fn parse_kv(s: &str) -> Vec<(String, String)> {
    s.split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .filter_map(|e| match e.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => {
                Some((k.trim().to_string(), v.trim().to_string()))
            }
            _ => {
                log::warn!("debug option '{e}' is not key=value; ignored");
                None
            }
        })
        .collect()
}

/// `NYXOV_PRIO="capture=N,encode=N"`: sets the nice value `N` of the
/// calling thread when `role` has one. A higher priority (negative `N`)
/// needs `CAP_SYS_NICE` on Linux; a failure is logged, not fatal. On
/// Windows `N` maps to a thread priority level.
pub fn set_thread_priority(role: &str) {
    let Ok(spec) = std::env::var("NYXOV_PRIO") else {
        return;
    };
    let Some((_, v)) = parse_kv(&spec).into_iter().find(|(k, _)| k == role) else {
        return;
    };
    let Ok(nice) = v.parse::<i32>() else {
        log::warn!("NYXOV_PRIO: {role}={v} is not a number; ignored");
        return;
    };
    match set_nice(nice) {
        Ok(()) => log::info!("NYXOV_PRIO: {role} thread nice {nice}"),
        Err(e) => log::warn!("NYXOV_PRIO: {role} thread nice {nice}: {e}"),
    }
}

/// Run the calling thread at background priority (nice +10 and lowest best-effort I/O
/// on Linux, background mode on Windows). A failure only logs at debug.
pub fn background_thread() {
    if let Err(e) = background_mode() {
        log::debug!("background thread priority: {e}");
    }
}

#[cfg(target_os = "linux")]
fn background_mode() -> std::io::Result<()> {
    set_nice(10)?;
    // SAFETY: ioprio_set takes plain integers: IOPRIO_WHO_PROCESS (1),
    // this thread's id, class BE (2) in the top bits, level 7 (lowest).
    // Not IDLE: that can starve a save while the game reads assets.
    let r = unsafe { libc::syscall(libc::SYS_ioprio_set, 1, libc::gettid(), (2 << 13) | 7) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "windows")]
fn background_mode() -> std::io::Result<()> {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    // SAFETY: the pseudo handle of the current thread is always valid.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
        .map_err(std::io::Error::other)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn background_mode() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
fn set_nice(nice: i32) -> std::io::Result<()> {
    // SAFETY: gettid has no preconditions. On Linux, PRIO_PROCESS with a
    // thread id sets the nice value of that thread only.
    let r = unsafe { libc::setpriority(libc::PRIO_PROCESS as _, libc::gettid() as _, nice) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "windows")]
fn set_nice(nice: i32) -> std::io::Result<()> {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_LOWEST,
        THREAD_PRIORITY_NORMAL,
    };
    let level = match nice {
        ..=-10 => THREAD_PRIORITY_HIGHEST,
        -9..=-1 => THREAD_PRIORITY_ABOVE_NORMAL,
        0 => THREAD_PRIORITY_NORMAL,
        1..=9 => THREAD_PRIORITY_BELOW_NORMAL,
        _ => THREAD_PRIORITY_LOWEST,
    };
    // SAFETY: the pseudo handle of the current thread is always valid.
    unsafe { SetThreadPriority(GetCurrentThread(), level) }.map_err(std::io::Error::other)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn set_nice(_nice: i32) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_from_config_maps_set_values() {
        use crate::config::DebugConfig;
        assert!(env_from_config(&DebugConfig::default()).is_empty());
        let d = DebugConfig {
            capture: Some("dxgi".into()),
            gpu_frames: Some(false),
            nv12: Some(false),
            nvenc: Some("preset=p4".into()),
            opus: Some("application=audio".into()),
            prio: Some("capture=-5".into()),
            log_level: Some("debug".into()),
        };
        let m = env_from_config(&d);
        let get = |k| m.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("NYXOV_CAPTURE"), Some("dxgi"));
        assert_eq!(get("NYXOV_GPU_FRAMES"), Some("0"));
        assert_eq!(get("NYXOV_NV12"), Some("0"));
        assert_eq!(get("NYXOV_NVENC"), Some("preset=p4"));
        assert_eq!(get("NYXOV_OPUS"), Some("application=audio"));
        assert_eq!(get("NYXOV_PRIO"), Some("capture=-5"));
        assert_eq!(get("NYXOV_LOG"), Some("debug"));
        // The defaults set nothing.
        let d = DebugConfig {
            gpu_frames: Some(true),
            nv12: Some(true),
            ..Default::default()
        };
        assert!(env_from_config(&d).is_empty());
    }

    #[test]
    fn parse_kv_skips_bad_entries() {
        let kv = parse_kv(" preset=p4, bf=0,,junk,=1, rc-lookahead = 0 ");
        let want = [("preset", "p4"), ("bf", "0"), ("rc-lookahead", "0")];
        assert_eq!(kv.len(), want.len());
        for ((k, v), (wk, wv)) in kv.iter().zip(want) {
            assert_eq!((k.as_str(), v.as_str()), (wk, wv));
        }
    }
}
