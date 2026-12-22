//! Temporary files and the leftovers of a killed job.

use super::*;

pub(super) static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Temporary directory for the 2-pass stats and the encoder test. It goes
/// away on drop.
pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new() -> Result<Self, ShrinkError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("nyxov-shrink-{pid}-{nanos}-{seq}"));
            match std::fs::create_dir(&p) {
                Ok(()) => return Ok(Self(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ShrinkError::BadInput(format!("temp dir: {e}"))),
            }
        }
        Err(ShrinkError::BadInput(
            "temp dir: could not allocate unique directory".into(),
        ))
    }

    /// Give the stats of a closed first pass their final names. x264 and x265
    /// do it when they close, but only log a failure: on Windows a virus
    /// scanner that reads the new file blocks the rename for a moment, and
    /// the second pass then finds no stats.
    pub(super) fn finish_stats(&self) {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            let mut failed = None;
            for e in std::fs::read_dir(&self.0).into_iter().flatten().flatten() {
                let path = e.path();
                if path.extension().is_some_and(|x| x == "temp")
                    && let Err(e) = std::fs::rename(&path, path.with_extension(""))
                {
                    failed = Some(e);
                }
            }
            let Some(e) = failed else { return };
            if Instant::now() >= end {
                log::warn!("shrink: cannot rename the stats: {e}");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!("shrink: cannot remove {}: {e}", self.0.display());
        }
    }
}

/// Is process `pid` gone? Where that cannot be told, a file untouched for a
/// day counts as left behind.
fn leftover(pid: Option<u32>, path: &Path) -> bool {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| libc::pid_t::try_from(p).ok()) {
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        return !alive;
    }
    let _ = pid;
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > std::time::Duration::from_secs(24 * 3600))
}

/// Remove `nyxov-shrink-*` temp dirs and `.<name>.*.part` files next to
/// `output` that a killed job left behind.
pub(super) fn sweep_leftovers(output: &Path) {
    let pid_of = |s: &str| s.split('.').next().and_then(|p| p.parse::<u32>().ok());
    let mut stale: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix("nyxov-shrink-")
                && leftover(
                    rest.split('-').next().and_then(|p| p.parse().ok()),
                    &e.path(),
                )
                && e.path().is_dir()
            {
                stale.push(e.path());
            }
        }
    }
    let name = output.file_name().map(|n| n.to_string_lossy().into_owned());
    let dir = output.parent().filter(|d| !d.as_os_str().is_empty());
    if let (Some(name), Ok(entries)) = (name, std::fs::read_dir(dir.unwrap_or(Path::new(".")))) {
        let prefix = format!(".{name}.");
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix(&prefix)
                && n.ends_with(".part")
                && leftover(pid_of(rest), &e.path())
            {
                stale.push(e.path());
            }
        }
    }
    for p in stale {
        let r = if p.is_dir() {
            std::fs::remove_dir_all(&p)
        } else {
            std::fs::remove_file(&p)
        };
        if let Err(e) = r {
            log::warn!("shrink: cannot remove {}: {e}", p.display());
        }
    }
}

/// A unique hidden temporary file in the folder of `output`. Same file system,
/// so the final rename is atomic.
pub(super) fn temp_output(output: &Path) -> Result<PathBuf, ShrinkError> {
    let name = output.file_name().map_or_else(
        || "shrink".to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = output.with_file_name(format!(".{name}.{pid}.{seq}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ShrinkError::BadInput(format!(
                    "create {}: {e}",
                    p.display()
                )));
            }
        }
    }
    Err(ShrinkError::BadInput(format!(
        "create temp file for {}: already exists",
        output.display()
    )))
}
