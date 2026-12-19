//! Opt-in debug switches from environment variables, for performance A/B
//! tests. All are off when the variable is unset. See
//! `local/bench/DEBUG_MODES.md`.

/// The debug variables of the capture and encode pipeline.
const VARS: [&str; 6] = [
    "REVRY_NV12",
    "REVRY_NVENC",
    "REVRY_OPUS",
    "REVRY_PRIO",
    "REVRY_GPU_FRAMES",
    "REVRY_CAPTURE",
];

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

/// `REVRY_PRIO="capture=N,encode=N"`: sets the nice value `N` of the
/// calling thread when `role` has one. A higher priority (negative `N`)
/// needs `CAP_SYS_NICE` on Linux; a failure is logged, not fatal. On
/// Windows `N` maps to a thread priority level.
pub fn set_thread_priority(role: &str) {
    let Ok(spec) = std::env::var("REVRY_PRIO") else {
        return;
    };
    let Some((_, v)) = parse_kv(&spec).into_iter().find(|(k, _)| k == role) else {
        return;
    };
    let Ok(nice) = v.parse::<i32>() else {
        log::warn!("REVRY_PRIO: {role}={v} is not a number; ignored");
        return;
    };
    match set_nice(nice) {
        Ok(()) => log::info!("REVRY_PRIO: {role} thread nice {nice}"),
        Err(e) => log::warn!("REVRY_PRIO: {role} thread nice {nice}: {e}"),
    }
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
    fn parse_kv_skips_bad_entries() {
        let kv = parse_kv(" preset=p4, bf=0,,junk,=1, rc-lookahead = 0 ");
        let want = [("preset", "p4"), ("bf", "0"), ("rc-lookahead", "0")];
        assert_eq!(kv.len(), want.len());
        for ((k, v), (wk, wv)) in kv.iter().zip(want) {
            assert_eq!((k.as_str(), v.as_str()), (wk, wv));
        }
    }
}
