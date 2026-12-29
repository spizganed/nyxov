// The Linux probes (portals, DRM, GNOME) have no caller on Windows.
#![cfg_attr(windows, allow(dead_code))]

use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nyxov_core::config::{self, Config};
#[cfg(any(not(target_os = "windows"), test))]
use nyxov_core::gnome;
use nyxov_core::gpu::{self, PciGpu};
#[cfg(target_os = "linux")]
use nyxov_core::ipc::DirectCapture;
use nyxov_core::ipc::{self, DaemonInfo, Request, Response, StatusInfo};
use nyxov_core::profile::{GpuProfile, ProfileSet, Vendor};
use nyxov_core::redact::{Identity, redact};
use nyxov_core::report::newest_clip;
#[cfg(target_os = "linux")]
use nyxov_kms::client::Failure;

use crate::selfcheck::{Checks, Mark};

const IPC_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
struct GpuEntry {
    card: String,
    gpu: PciGpu,
    driver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegEncoders {
    pub nvenc: String,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub vaapi: String,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub amf: String,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub qsv: String,
    pub software: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FfmpegInfo {
    version: String,
    encoders: Option<FfmpegEncoders>,
}

#[cfg(any(not(target_os = "windows"), test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct PortalInfo {
    screencast: bool,
    global_shortcuts: bool,
    note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub nyxov_version: String,
    pub distro: String,
    pub kernel: String,
    pub desktop: String,
    pub session: String,
    pub gpus: Vec<String>,
    pub profile: String,
    pub encoder_backend: String,
    /// The daemon encodes on the CPU because no GPU encoder opened.
    pub encoder_warning: Option<String>,
    pub ffmpeg_version: String,
    pub ffmpeg_encoders: Option<FfmpegEncoders>,
    pub pipewire_version: Option<String>,
    pub portal_screencast: Option<String>,
    pub portal_global_shortcuts: Option<String>,
    pub daemon_status: String,
    /// Linux only: VA-API driver check for Intel/AMD GPUs.
    pub vaapi_driver: Option<String>,
    /// Linux only: NVIDIA driver lines (report and warnings). Empty when the module is absent.
    pub nvidia: Vec<String>,
    /// Linux only: a slow PCIe link and errors of the GPU in the kernel log.
    pub gpu_health: Vec<String>,
    /// Linux only: the check tag and the state of `direct_capture`.
    pub direct_capture: Option<(&'static str, String)>,
}

impl DoctorReport {
    /// Plain-English troubleshooting checks (`[OK]` / `[WARN]` / `[FIX]`)
    /// with actionable steps so `nyxov doctor` works as an all-in-one
    /// self-diagnosis tool.
    pub fn diagnose(&self) -> Vec<(&'static str, String)> {
        let mut items = Vec::new();
        if self.daemon_status.starts_with("running") {
            items.push(("OK", format!("Replay daemon is {}.", self.daemon_status)));
        } else {
            items.push((
                "WARN",
                format!(
                    "Replay daemon is {}. Start it with `nyxov daemon` or open the Nyxov app.",
                    self.daemon_status
                ),
            ));
        }
        if self.gpus.is_empty() {
            items.push((
                "WARN",
                "No GPU detected; encoding will fall back to CPU (libx264).".into(),
            ));
        } else if let Some(w) = &self.encoder_warning {
            items.push(("WARN", format!("Encoder: {w}")));
        } else {
            items.push(("OK", format!("Encoder ready: {}.", self.encoder_backend)));
        }
        for line in &self.nvidia {
            if let Some(warn) = line.strip_prefix("Warning: ") {
                items.push(("FIX", warn.to_string()));
            }
        }
        for line in &self.gpu_health {
            if let Some(warn) = line.strip_prefix("Warning: ") {
                items.push(("WARN", warn.to_string()));
            }
        }
        if self
            .ffmpeg_version
            .to_ascii_lowercase()
            .contains("not found")
        {
            items.push((
                "FIX",
                "FFmpeg was not found. Reinstall Nyxov (or install FFmpeg).".into(),
            ));
        } else {
            items.push(("OK", format!("FFmpeg: {}.", self.ffmpeg_version)));
        }
        if self.session == "wayland" {
            match self.portal_screencast.as_deref() {
                Some(sc) if sc.starts_with("available") => {
                    items.push(("OK", "Wayland ScreenCast portal is available.".into()));
                }
                Some(sc) => {
                    items.push((
                        "FIX",
                        format!(
                            "Wayland ScreenCast portal is {sc}. Install xdg-desktop-portal and your desktop backend (kde, gnome, wlr, or hyprland)."
                        ),
                    ));
                }
                None => {}
            }
            if let Some(gs) = self.portal_global_shortcuts.as_deref()
                && !gs.starts_with("available")
            {
                items.push((
                    "WARN",
                    format!(
                        "GlobalShortcuts portal is {gs}. Hotkeys may need evdev permissions or desktop portal support."
                    ),
                ));
            }
        }
        if let Some((tag, state)) = &self.direct_capture
            && state != "off"
        {
            items.push((*tag, format!("Direct capture: {state}.")));
        }
        items
    }

    /// Human-friendly troubleshooting summary followed by the paste-ready
    /// system block for GitHub issues.
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let checks = self.diagnose();
        let problems = checks.iter().filter(|(s, _)| *s != "OK").count();
        let _ = writeln!(out, "Nyxov Doctor ({})", self.nyxov_version);
        if problems == 0 {
            let _ = writeln!(out, "Status: All checks passed.");
        } else {
            let _ = writeln!(
                out,
                "Status: {problems} item(s) need attention (see [WARN]/[FIX] below)."
            );
        }
        let _ = writeln!(out);
        for (tag, msg) in &checks {
            let _ = writeln!(out, "  [{tag}] {msg}");
        }
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Need help? Copy the block below into a bug report, or run `nyxov doctor report` for a full redacted bundle:"
        );
        out.push_str(&self.format_paste_ready());
        out
    }

    pub fn format_paste_ready(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "```text");
        let _ = writeln!(out, "Nyxov: {}", self.nyxov_version);
        let _ = writeln!(out, "Distro: {}", self.distro);
        let _ = writeln!(out, "Kernel: {}", self.kernel);
        let _ = writeln!(
            out,
            "Desktop / Session: {} / {}",
            self.desktop, self.session
        );
        if self.gpus.is_empty() {
            let _ = writeln!(out, "GPU: none");
        } else {
            for gpu in &self.gpus {
                let _ = writeln!(out, "GPU: {gpu}");
            }
        }
        let _ = writeln!(out, "Profile: {}", self.profile);
        let _ = writeln!(out, "Encoder backend: {}", self.encoder_backend);
        if let Some(w) = &self.encoder_warning {
            let _ = writeln!(out, "Warning: {w}");
        }
        let _ = writeln!(out, "FFmpeg: {}", self.ffmpeg_version);
        if let Some(ref enc) = self.ffmpeg_encoders {
            #[cfg(target_os = "windows")]
            let _ = writeln!(
                out,
                "FFmpeg encoders: nvenc=[{}], amf=[{}], qsv=[{}], software=[{}]",
                enc.nvenc, enc.amf, enc.qsv, enc.software
            );
            #[cfg(not(target_os = "windows"))]
            let _ = writeln!(
                out,
                "FFmpeg encoders: nvenc=[{}], vaapi=[{}], software=[{}]",
                enc.nvenc, enc.vaapi, enc.software
            );
        }
        if let Some(ref v) = self.vaapi_driver {
            let _ = writeln!(out, "VA-API driver: {v}");
        }
        for line in self.nvidia.iter().chain(&self.gpu_health) {
            let _ = writeln!(out, "{line}");
        }
        if let Some(ref pw) = self.pipewire_version {
            let _ = writeln!(out, "PipeWire: {pw}");
        }
        if let (Some(sc), Some(gs)) = (&self.portal_screencast, &self.portal_global_shortcuts) {
            let _ = writeln!(out, "Portals: ScreenCast={sc}, GlobalShortcuts={gs}");
        }
        if let Some((_, state)) = &self.direct_capture {
            let _ = writeln!(out, "Direct capture: {state}");
        }
        let _ = writeln!(out, "Daemon: {}", self.daemon_status);
        let _ = writeln!(out, "```");
        out
    }
}

pub fn run() -> Result<(), String> {
    let report = collect();
    crate::end_on_closed_pipe();
    print!("{}", redact(&report.format_human(), &doctor_identity()));
    println!("\nTo test the recorder and the encoders too: nyxov doctor full (about a minute)");
    Ok(())
}

fn collect() -> DoctorReport {
    #[cfg(target_os = "windows")]
    let (distro, kernel, desktop, session) = (
        "Windows".to_string(),
        run_cmd("cmd", &["/C", "ver"])
            .and_then(|out| parse_windows_ver(&out))
            .unwrap_or_else(|| "windows".into()),
        "Windows".to_string(),
        "win32".to_string(),
    );
    #[cfg(not(target_os = "windows"))]
    let (distro, kernel, desktop, session) = (
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| parse_os_release(&s))
            .unwrap_or_else(|| "unknown".into()),
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| run_cmd("uname", &["-r"]).map(|s| s.trim().to_string()))
            .unwrap_or_else(|| "unknown".into()),
        env_nonempty("XDG_CURRENT_DESKTOP").unwrap_or_else(|| "unknown".into()),
        env_nonempty("XDG_SESSION_TYPE").unwrap_or_else(|| "unknown".into()),
    );

    #[cfg(target_os = "windows")]
    let gpu_entries: Vec<GpuEntry> = nyxov_core::gpu::probe_system()
        .into_iter()
        .enumerate()
        .map(|(i, gpu)| GpuEntry {
            card: format!("gpu{i}"),
            gpu,
            driver: Some("dxgi".into()),
        })
        .collect();
    #[cfg(not(target_os = "windows"))]
    let gpu_entries = probe_drm_with_drivers(Path::new("/sys/class/drm"));
    let gpus = gpu_entries
        .iter()
        .map(|entry| {
            let driver = entry.driver.as_deref().unwrap_or("unknown");
            format!("{}: {} ({driver})", entry.card, entry.gpu.pci_id())
        })
        .collect();

    let daemon_status_res = query_status();
    let daemon_info_res = if daemon_status_res.is_ok() {
        query_info()
    } else {
        None
    };

    let on_cpu = daemon_status_res.as_ref().map(StatusInfo::cpu_encode);
    // NVENC may refuse a second session while the daemon records with it.
    let probes = probe_encoders(&gpu_entries, |vendor| {
        on_cpu != Ok(false) || (cfg!(not(windows)) && vendor != Vendor::Nvidia)
    });

    let (profile, mut encoder_backend) = summarize_profile(&gpu_entries, daemon_info_res.as_ref());
    // The status hint carries the daemon warning: no GPU encoder opened.
    let cpu_encode = on_cpu.unwrap_or_else(|_| no_encoder_opens(&probes));
    if cpu_encode {
        encoder_backend = "software (libx264)".into();
    }
    let encoder_warning = cpu_encode.then(|| cpu_warning(&probes));

    let ffmpeg = probe_ffmpeg();

    #[cfg(target_os = "windows")]
    let vaapi_driver = None;
    #[cfg(not(target_os = "windows"))]
    let vaapi_driver = check_vaapi_driver(&gpu_entries, &vaapi_driver_dirs(&env_nonempty), &probes);

    #[cfg(target_os = "windows")]
    let nvidia = Vec::new();
    #[cfg(not(target_os = "windows"))]
    let nvidia = {
        let mut lines = nvidia_lines(
            read_trimmed("/sys/module/nvidia/version").as_deref(),
            read_trimmed("/sys/module/nvidia_drm/parameters/modeset").as_deref(),
            &session,
        );
        #[cfg(target_os = "linux")]
        if let Ok(version) = std::fs::read_to_string("/proc/driver/nvidia/version") {
            let gpu = std::fs::read_dir("/proc/driver/nvidia/gpus")
                .ok()
                .and_then(|mut d| d.next()?.ok())
                .and_then(|d| std::fs::read_to_string(d.path().join("information")).ok());
            lines.push(nvidia_module_line(&version, &gpu.unwrap_or_default()));
        }
        #[cfg(target_os = "linux")]
        lines.push(format!(
            "NVIDIA P0 profile: {}",
            nyxov_core::nvidia_profile::status()
        ));
        lines
    };
    #[cfg(target_os = "windows")]
    let gpu_health = Vec::new();
    #[cfg(not(target_os = "windows"))]
    let gpu_health = {
        let mut lines = pcie_link_lines(Path::new("/sys/class/drm"), &gpu_entries);
        // `-k` would show only this boot, and a lost GPU ends in a reboot.
        let log = run_cmd(
            "journalctl",
            &[
                "-q",
                "--no-pager",
                "-o",
                "short-iso",
                "--since=-7d",
                "-g",
                GPU_ERRORS,
                "_TRANSPORT=kernel",
            ],
        );
        lines.extend(gpu_error_lines(&log.unwrap_or_default()));
        lines
    };

    #[cfg(target_os = "windows")]
    let (pipewire_version, portal_screencast, portal_global_shortcuts) = (None, None, None);
    #[cfg(not(target_os = "windows"))]
    let (pipewire_version, portal_screencast, portal_global_shortcuts) = {
        let pipewire_version = run_cmd("pipewire", &["--version"])
            .and_then(|out| parse_pipewire_version(&out))
            .or_else(|| {
                ldconfig_sonames()
                    .iter()
                    .any(|n| n.starts_with("libpipewire-0.3.so."))
                    .then(|| "library present (pipewire binary not on PATH)".to_string())
            })
            .unwrap_or_else(|| "not found".into());
        let portals = probe_portals();
        let (portal_screencast, portal_global_shortcuts) = match portals.note {
            Some(ref note) => (note.clone(), note.clone()),
            None => (
                yes_no(portals.screencast).into(),
                global_shortcuts_line(portals.global_shortcuts, &desktop),
            ),
        };
        (
            Some(pipewire_version),
            Some(portal_screencast),
            Some(portal_global_shortcuts),
        )
    };

    #[cfg(not(target_os = "linux"))]
    let direct_capture = None;
    #[cfg(target_os = "linux")]
    let direct_capture = Some(direct_line(
        Config::load(&config::config_path()).is_ok_and(|c| c.direct_capture),
        daemon_status_res.as_ref().ok().map(|s| s.direct_capture),
        nyxov_kms::client::check(),
    ));

    let daemon_status = match daemon_status_res {
        Ok(s) => format!(
            "running (buffering={}, paused={}, halted={}, buffer={}s, retained={}s, drops={})",
            s.buffering, s.paused, s.halted, s.buffer_seconds, s.retained_seconds, s.drops
        ),
        Err(_) => "not running".into(),
    };

    DoctorReport {
        nyxov_version: env!("CARGO_PKG_VERSION").into(),
        distro,
        kernel,
        desktop,
        session,
        gpus,
        profile,
        encoder_backend,
        encoder_warning,
        ffmpeg_version: ffmpeg.version,
        ffmpeg_encoders: ffmpeg.encoders,
        pipewire_version,
        portal_screencast,
        portal_global_shortcuts,
        daemon_status,
        vaapi_driver,
        nvidia,
        gpu_health,
        direct_capture,
    }
}

/// The state of `direct_capture`: the setting, what the daemon says and if
/// the helper works.
#[cfg(target_os = "linux")]
fn direct_line(
    on: bool,
    daemon: Option<DirectCapture>,
    helper: Result<(), Failure>,
) -> (&'static str, String) {
    match (on, daemon, helper) {
        (false, _, Err(Failure::NotSetUp)) => ("OK", "off".into()),
        (false, ..) => (
            "WARN",
            "off, but the helper is still set up, so programs you run can read your screen (undo: sudo nyxov remove-direct-capture)".into(),
        ),
        (true, Some(DirectCapture::Active), _) => ("OK", "on, records directly".into()),
        (true, Some(DirectCapture::Portal(why)), _) => {
            ("WARN", format!("on, but the portal records: {}", why.text()))
        }
        (true, _, Ok(())) => ("OK", "on, starts with the next recording".into()),
        (true, _, Err(e)) => ("WARN", format!("on, but the portal will record: {e}")),
    }
}

#[cfg(any(not(target_os = "windows"), test))]
fn read_trimmed(path: &str) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `open` or `closed` kernel module, and if the GPU runs its own firmware
/// (GSP), from the texts of `/proc/driver/nvidia`.
#[cfg(any(target_os = "linux", test))]
fn nvidia_module_line(version: &str, gpu: &str) -> String {
    let module = match version.contains("Open Kernel Module") {
        true => "open",
        false => "closed",
    };
    let gsp = gpu
        .lines()
        .find_map(|l| l.strip_prefix("GPU Firmware:"))
        .map_or("unknown", str::trim);
    let gsp = if gsp == "N/A" { "off" } else { gsp };
    format!("NVIDIA kernel module: {module}, GPU firmware (GSP): {gsp}")
}

/// Report lines for the NVIDIA kernel module. Absent files give no lines.
#[cfg(any(not(target_os = "windows"), test))]
fn nvidia_lines(version: Option<&str>, modeset: Option<&str>, session: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(v) = version {
        out.push(format!("NVIDIA driver: {v}"));
    }
    if let Some(m) = modeset {
        out.push(format!("NVIDIA DRM modeset: {m}"));
        if m == "N" && session == "wayland" {
            out.push("Warning: nvidia_drm modeset is N on a Wayland session. Enable it with the kernel parameter nvidia-drm.modeset=1.".into());
        }
    }
    out
}

#[cfg(any(not(target_os = "windows"), test))]
fn global_shortcuts_line(exported: bool, desktop: &str) -> String {
    let backend = exported
        .then(|| backend_supports_global_shortcuts(desktop))
        .flatten();
    let provider =
        (exported && backend != Some(false) && desktop.to_ascii_lowercase().contains("gnome"))
            .then(gnome_provider_present)
            .flatten();
    let line = format_global_shortcuts(exported, backend, provider, desktop);
    if line != "available" || !gnome::is_gnome(desktop) {
        return line;
    }
    let keys = Config::load(&config::config_path())
        .unwrap_or_default()
        .hotkey;
    let keys = [
        keys.save_clip,
        keys.toggle_buffer,
        keys.toggle_recording,
        keys.save_last,
        keys.marker,
    ];
    let taken: Vec<String> = gnome::installed_conflicts(&keys.each_ref().map(String::as_str))
        .into_iter()
        .zip(&keys)
        .filter_map(|(by, key)| by.map(|by| format!("{key} is taken by GNOME ({by})")))
        .collect();
    if taken.is_empty() {
        line
    } else {
        format!("available, but {}", taken.join("; "))
    }
}

/// What the encoder probe of the daemon says about one GPU.
struct EncoderProbe {
    vendor: Vendor,
    /// The codecs that open. `None`: the probe hung or crashed.
    codecs: Option<Vec<&'static str>>,
    /// See [`gpu::driver_too_old`].
    too_old: Option<String>,
}

/// Tries the encoders of the GPUs of a `wanted` vendor, as the daemon does
/// at its start.
fn probe_encoders(gpus: &[GpuEntry], wanted: impl Fn(Vendor) -> bool) -> Vec<EncoderProbe> {
    let mut probes = Vec::new();
    for gpu in gpus.iter().map(|e| e.gpu).filter(PciGpu::has_encoder) {
        let Some(vendor) = gpu.vendor().filter(|&v| wanted(v)) else {
            continue;
        };
        let mut cmd = Command::new(crate::daemon_program());
        cmd.args(["--probe-encoder", vendor_name(vendor)])
            .args(["--probe-gpu", &gpu.pci_id()])
            .env("NYXOV_LOG", "error");
        let out = run_child(cmd, Duration::from_secs(10)).ok();
        probes.push(EncoderProbe {
            vendor,
            too_old: out.as_ref().and_then(|o| gpu::driver_too_old(&o.stderr)),
            codecs: out
                .filter(|o| o.status.is_some_and(|st| st.success()))
                .map(|o| probed_codecs(&o.stdout)),
        });
    }
    probes
}

/// The codecs in the answer of `--probe-encoder`.
fn probed_codecs(answer: &str) -> Vec<&'static str> {
    [
        ("h264", "h264=true"),
        ("hevc", "hevc=true"),
        ("av1", "av1=true"),
    ]
    .into_iter()
    .filter(|(_, yes)| answer.lines().any(|l| l == *yes))
    .map(|(codec, _)| codec)
    .collect()
}

/// `true` when no GPU opens an encoder, for example without its driver. A
/// probe that hangs or crashes says nothing.
fn no_encoder_opens(probes: &[EncoderProbe]) -> bool {
    !probes.is_empty()
        && probes
            .iter()
            .all(|p| p.codecs.as_ref().is_some_and(Vec::is_empty))
}

fn cpu_warning(probes: &[EncoderProbe]) -> String {
    let fix = match probes.iter().find_map(|p| p.too_old.as_deref()) {
        Some(why) => format!("Update the driver of your graphics card. FFmpeg says: {why}"),
        None => "Install the driver of your graphics card. If it is installed, report your GPU with this output.".into(),
    };
    format!(
        "No GPU encoder opened, so Nyxov records on the CPU (libx264). This costs game FPS. {fix}"
    )
}

fn summarize_profile(gpu_entries: &[GpuEntry], info: Option<&DaemonInfo>) -> (String, String) {
    if let Some(info) = info {
        if let Some(prof) = info.active.as_ref().or(info.recommended.as_ref()) {
            return (
                format_profile(prof, None),
                vendor_backend(prof.architecture.vendor).into(),
            );
        }
        if info.profile_error.is_some() {
            return ("error (see daemon logs)".into(), "none".into());
        }
    }

    let pci_gpus: Vec<PciGpu> = gpu_entries.iter().map(|e| e.gpu).collect();
    let config = Config::load(&config::config_path()).unwrap_or_default();
    let set = ProfileSet::builtin();
    let choice = gpu::GpuChoice::parse(config.gpu.as_deref());
    let chosen = gpu::choose_gpu(&pci_gpus, choice).map(std::slice::from_ref);
    if let Some(prof) = gpu::resolve_profile(
        &set,
        chosen.unwrap_or_default(),
        config.profile.as_deref(),
        None,
    ) {
        let mut resolved = prof.clone();
        config.encode.apply(&mut resolved.recommended);
        let note = (info.is_none()).then_some("offline");
        return (
            format_profile(&resolved, note),
            vendor_backend(resolved.architecture.vendor).into(),
        );
    }

    ("none".into(), "none".into())
}

fn format_profile(profile: &GpuProfile, note: Option<&str>) -> String {
    // The daemon's CPU profile (no GPU profile matched) has no real vendor.
    let name = match profile.architecture.generation.as_str() {
        "cpu" => "cpu".to_string(),
        g => format!("{}/{g}", vendor_name(profile.architecture.vendor)),
    };
    let base = format!(
        "{name} ({}, {})",
        profile.recommended.codec, profile.recommended.rate_control
    );
    match note {
        Some(n) => format!("{base} [{n}]"),
        None => base,
    }
}

fn vendor_name(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Nvidia => "nvidia",
        Vendor::Amd => "amd",
        Vendor::Intel => "intel",
    }
}

fn vendor_backend(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Nvidia => "nvenc",
        Vendor::Amd if cfg!(windows) => "amf",
        Vendor::Intel if cfg!(windows) => "qsv",
        Vendor::Amd | Vendor::Intel => "vaapi",
    }
}

fn query_status() -> Result<StatusInfo, ()> {
    let sock = ipc::socket_path();
    match crate::send_to(&sock, &Request::Status, Some(IPC_TIMEOUT)) {
        Ok(Response::Status(status)) => Ok(status),
        _ => Err(()),
    }
}

fn query_info() -> Option<DaemonInfo> {
    let sock = ipc::socket_path();
    match crate::send_to(&sock, &Request::Info, Some(IPC_TIMEOUT)) {
        Ok(Response::Info(info)) => Some(info),
        _ => None,
    }
}

/// A GPU whose PCIe link has fewer lanes than the card and its slot can do.
/// Checks each link up to the CPU: AMD and Intel cards have a bridge of their
/// own, and the link of the slot is above it.
#[cfg(any(not(target_os = "windows"), test))]
fn pcie_link_lines(drm_root: &Path, gpus: &[GpuEntry]) -> Vec<String> {
    let lanes = |dev: &Path, file: &str| -> Option<u32> {
        let text = std::fs::read_to_string(dev.join(file)).ok()?;
        text.trim().parse().ok().filter(|n| (1..=32).contains(n))
    };
    let mut out = Vec::new();
    for g in gpus {
        let Ok(dev) = std::fs::canonicalize(drm_root.join(&g.card).join("device")) else {
            continue;
        };
        let slow = dev
            .ancestors()
            .zip(dev.ancestors().skip(1))
            .find_map(|(d, port)| {
                let now = lanes(d, "current_link_width")?;
                let max = lanes(d, "max_link_width")?.min(lanes(port, "max_link_width")?);
                (now < max).then_some((now, max))
            });
        if let Some((now, max)) = slow {
            out.push(format!(
                "Warning: {} uses {now} of {max} PCIe lanes. On a desktop PC the card may sit loose: switch the PC off, unplug it and reseat the card. On some laptops this is normal.",
                g.card
            ));
        }
    }
    out
}

/// What [`gpu_error_lines`] looks for in the kernel log.
#[cfg(not(target_os = "windows"))]
const GPU_ERRORS: &str = "NVRM: Xid|amdgpu.*GPU reset begin";

/// GPU errors of `journalctl -o short-iso`. Only the date and the error code
/// go out: the lines have the name of the PC.
#[cfg(any(not(target_os = "windows"), test))]
fn gpu_error_lines(log: &str) -> Vec<String> {
    // (error, how often, last date). Xid 79 is not one of many: it is a warning.
    let mut found: Vec<(String, u32, &str)> = Vec::new();
    let mut lost = None;
    for line in log.lines() {
        let date = line.get(..10).unwrap_or_default();
        let error = if line.contains("GPU reset begin") {
            "amdgpu reset".to_string()
        } else {
            // "NVRM: Xid (PCI:0000:26:00): 79, GPU has fallen off the bus."
            let code = line
                .split_once("NVRM: Xid (")
                .and_then(|(_, r)| r.split_once("): "))
                .map(|(_, r)| {
                    r.chars()
                        .take_while(char::is_ascii_digit)
                        .collect::<String>()
                });
            match code {
                Some(c) if !c.is_empty() => format!("Xid {c}"),
                _ => continue,
            }
        };
        if error == "Xid 79" {
            lost = Some(date);
        }
        match found.iter_mut().find(|(e, ..)| *e == error) {
            Some((_, n, last)) => {
                *n += 1;
                *last = date;
            }
            None => found.push((error, 1, date)),
        }
    }
    let mut out = Vec::new();
    if let Some(date) = lost {
        out.push(format!(
            "Warning: the PC lost the connection to the graphics card on {date} (NVIDIA Xid 79). Check that the card and its power plugs sit tight. Heat, the power supply or a failing card can cause it too."
        ));
    }
    if !found.is_empty() {
        let list: Vec<String> = found
            .iter()
            .map(|(e, n, last)| format!("{e} ({n}x, last {last})"))
            .collect();
        out.push(format!(
            "GPU errors in the last 7 days: {}",
            list.join(", ")
        ));
    }
    out
}

#[cfg(any(not(target_os = "windows"), test))]
fn probe_drm_with_drivers(drm_root: &Path) -> Vec<GpuEntry> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut cards: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("card")?;
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some((name, e.path()))
        })
        .collect();
    cards.sort();

    let mut out = Vec::new();
    for (card, path) in cards {
        let dev = path.join("device");
        let Some(vendor_id) = read_hex(&dev.join("vendor")) else {
            continue;
        };
        let Some(device_id) = read_hex(&dev.join("device")) else {
            continue;
        };
        let vram_bytes = std::fs::read_to_string(dev.join("mem_info_vram_total"))
            .ok()
            .and_then(|t| t.trim().parse().ok());
        let driver = std::fs::read_link(dev.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        out.push(GpuEntry {
            card,
            gpu: PciGpu {
                vendor_id,
                device_id,
                vram_bytes,
            },
            driver,
        });
    }
    out
}

#[cfg(any(not(target_os = "windows"), test))]
fn read_hex(path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    u16::from_str_radix(trimmed.strip_prefix("0x").unwrap_or(trimmed), 16).ok()
}

fn probe_ffmpeg_cli(program: &Path) -> Option<FfmpegInfo> {
    let version = run_cmd_path(program, &["-hide_banner", "-version"])
        .and_then(|out| parse_ffmpeg_version(&out))?;
    let encoders_out = run_cmd_path(program, &["-hide_banner", "-encoders"]).unwrap_or_default();
    Some(FfmpegInfo {
        version,
        encoders: Some(parse_ffmpeg_encoders(&encoders_out)),
    })
}

#[cfg(any(target_os = "windows", test))]
fn find_bundled_ffmpeg_dlls(dir: &Path, lib: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let lower = name.to_ascii_lowercase();
            let rest = lower.strip_prefix(lib)?.strip_suffix(".dll")?;
            ((rest.is_empty() || rest.starts_with('-')) && e.path().is_file()).then_some(name)
        })
        .collect();
    found.sort();
    found
}

/// The FFmpeg version that the bundled libavutil reports.
#[cfg(target_os = "windows")]
fn bundled_ffmpeg_version(dir: &Path) -> Option<String> {
    let dll = dir.join(find_bundled_ffmpeg_dlls(dir, "avutil").pop()?);
    // SAFETY: our own FFmpeg DLL. `av_version_info` takes nothing and returns
    // a static C string, copied before the library closes.
    unsafe {
        let lib = libloading::Library::new(dll).ok()?;
        let info: libloading::Symbol<unsafe extern "C" fn() -> *const std::ffi::c_char> =
            lib.get(b"av_version_info\0").ok()?;
        let text = std::ffi::CStr::from_ptr(info());
        Some(text.to_string_lossy().into_owned())
    }
}

fn probe_ffmpeg() -> FfmpegInfo {
    #[cfg(target_os = "windows")]
    {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        // Nyxov runs with these. An `ffmpeg` in PATH is another program.
        if let Some(ref dir) = exe_dir {
            let bundled = find_bundled_ffmpeg_dlls(dir, "avcodec").join(", ");
            if !bundled.is_empty() {
                return FfmpegInfo {
                    version: match bundled_ffmpeg_version(dir) {
                        Some(v) => format!("{v} (bundled: {bundled})"),
                        None => format!("bundled ({bundled})"),
                    },
                    encoders: None,
                };
            }
        }

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(ref dir) = exe_dir {
            let sibling = dir.join("ffmpeg.exe");
            if sibling.is_file() {
                candidates.push(sibling);
            }
        }
        candidates.push(PathBuf::from("ffmpeg"));
        let default_ffmpeg = PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe");
        if default_ffmpeg.is_file() {
            candidates.push(default_ffmpeg);
        }

        for candidate in &candidates {
            if let Some(info) = probe_ffmpeg_cli(candidate) {
                return info;
            }
        }

        FfmpegInfo {
            version: "not found".into(),
            encoders: None,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let appdir = std::env::var("APPDIR")
            .ok()
            .filter(|d| d.len() > 1 && std::env::var_os("APPIMAGE").is_some());
        let (sonames, in_image) = match appdir {
            Some(dir) => (list_dir_sonames(&Path::new(&dir).join("usr/lib")), true),
            None => (ldconfig_sonames(), false),
        };
        let ldd = (!in_image)
            .then(|| {
                let daemon = std::env::current_exe().ok()?.with_file_name("nyxov-daemon");
                run_cmd_path(Path::new("ldd"), &[daemon.to_str()?])
            })
            .flatten()
            .unwrap_or_default();
        let bundled = bundled_line(&ldd);
        // Next to our own FFmpeg, an `ffmpeg` in PATH is another program.
        let cli = (!in_image && bundled.is_none())
            .then(|| probe_ffmpeg_cli(Path::new("ffmpeg")))
            .flatten();
        let libs = ffmpeg_mismatch(&ldd, &sonames).or(bundled).or_else(|| {
            ffmpeg_libs_line(&sonames).map(|l| match in_image {
                true => format!("{l} (bundled in the AppImage)"),
                false => l,
            })
        });
        match (libs, cli) {
            (Some(l), Some(c)) => FfmpegInfo {
                version: format!("{l}; ffmpeg CLI {}", c.version),
                encoders: c.encoders,
            },
            (Some(l), None) => FfmpegInfo {
                version: l,
                encoders: None,
            },
            (None, Some(c)) => c,
            (None, None) => FfmpegInfo {
                version: "not found".into(),
                encoders: None,
            },
        }
    }
}

/// Sonames of the FFmpeg and PipeWire libraries that `ldconfig -p` lists.
#[cfg(not(target_os = "windows"))]
fn ldconfig_sonames() -> Vec<String> {
    ["/sbin/ldconfig", "/usr/sbin/ldconfig", "ldconfig"]
        .iter()
        .find_map(|p| run_cmd(p, &["-p"]))
        .map(|out| parse_ldconfig(&out))
        .unwrap_or_default()
}

/// Sonames of the FFmpeg libraries in one folder (the AppImage's `usr/lib`).
#[cfg(not(target_os = "windows"))]
fn list_dir_sonames(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_av_lib(n))
        .collect()
}

#[cfg(any(not(target_os = "windows"), test))]
const FFMPEG_LIBS: [&str; 6] = [
    "libavcodec",
    "libavformat",
    "libavfilter",
    "libavutil",
    "libswscale",
    "libswresample",
];

/// After the library name: `.so.N`, or `-nyxov.so.N` for our bundle.
#[cfg(any(not(target_os = "windows"), test))]
fn so_suffix<'a>(name: &'a str, base: &str) -> Option<&'a str> {
    let rest = name.strip_prefix(base)?;
    rest.strip_prefix("-nyxov")
        .unwrap_or(rest)
        .strip_prefix(".so.")
}

#[cfg(any(not(target_os = "windows"), test))]
fn is_av_lib(name: &str) -> bool {
    FFMPEG_LIBS.iter().any(|b| so_suffix(name, b).is_some())
}

/// FFmpeg and PipeWire sonames from `ldconfig -p` output. 32-bit entries
/// (flags without an architecture) are skipped on 64-bit hosts.
#[cfg(any(not(target_os = "windows"), test))]
fn parse_ldconfig(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let name = line.split_whitespace().next()?;
            if !(is_av_lib(name) || name.starts_with("libpipewire-0.3.so.")) {
                return None;
            }
            let flags = line.split('(').nth(1)?.split(')').next()?;
            (!cfg!(target_pointer_width = "64") || flags.contains(',')).then(|| name.to_string())
        })
        .collect()
}

/// The highest `base.so.N` in `sonames`.
#[cfg(any(not(target_os = "windows"), test))]
fn newest_soname<'a>(sonames: &'a [String], base: &str) -> Option<&'a str> {
    sonames
        .iter()
        .filter_map(|n| Some((so_suffix(n, base)?.parse::<u32>().ok()?, n.as_str())))
        .max()
        .map(|(_, n)| n)
}

/// FFmpeg release that ships this libavcodec major.
#[cfg(any(not(target_os = "windows"), test))]
fn ffmpeg_release(avcodec_major: u32) -> Option<u32> {
    (60..=63)
        .contains(&avcodec_major)
        .then(|| avcodec_major - 54)
}

#[cfg(any(not(target_os = "windows"), test))]
fn avcodec_release(soname: &str) -> Option<u32> {
    ffmpeg_release(so_suffix(soname, "libavcodec")?.parse().ok()?)
}

/// The bundled FFmpeg that `ldd` resolved for the daemon (deb, rpm,
/// tarball): `libavcodec-nyxov.so.63 (FFmpeg 9), bundled in /usr/lib/nyxov`.
#[cfg(any(not(target_os = "windows"), test))]
fn bundled_line(ldd: &str) -> Option<String> {
    ldd.lines().find_map(|line| {
        let (name, path) = line.trim().split_once(" => ")?;
        name.starts_with("libavcodec-nyxov.so.").then_some(())?;
        let dir = Path::new(path.split_whitespace().next()?).parent()?;
        let release = avcodec_release(name).map_or(String::new(), |r| format!(" (FFmpeg {r})"));
        Some(format!("{name}{release}, bundled in {}", dir.display()))
    })
}

/// What the system offers: `libavcodec.so.62 (FFmpeg 8), libavformat.so.62, ...`.
/// `None` without libavcodec.
#[cfg(any(not(target_os = "windows"), test))]
fn ffmpeg_libs_line(sonames: &[String]) -> Option<String> {
    newest_soname(sonames, "libavcodec")?;
    let parts: Vec<String> = FFMPEG_LIBS
        .iter()
        .map(|base| match newest_soname(sonames, base) {
            Some(n) => match avcodec_release(n) {
                Some(r) => format!("{n} (FFmpeg {r})"),
                None => n.to_string(),
            },
            None => format!("{base} missing"),
        })
        .collect();
    Some(parts.join(", "))
}

/// The libraries `ldd` reports as "not found" for the daemon, against what
/// the system has. `None` when nothing is missing.
#[cfg(any(not(target_os = "windows"), test))]
fn ffmpeg_mismatch(ldd: &str, sonames: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    let mut release = None;
    let mut bundle = false;
    for line in ldd.lines().filter(|l| l.contains("not found")) {
        let needed = line.split_whitespace().next()?;
        if !is_av_lib(needed) {
            continue;
        }
        if needed.contains("-nyxov.so.") {
            bundle = true;
            parts.push(format!("needs {needed}"));
            continue;
        }
        let base = needed.split(".so.").next()?;
        let have = newest_soname(sonames, base).unwrap_or("no such library");
        parts.push(format!("needs {needed}, system has {have}"));
        release = release.or_else(|| avcodec_release(needed));
    }
    if parts.is_empty() {
        return None;
    }
    if bundle {
        return Some(format!(
            "nyxov-daemon {} (the bundled FFmpeg is missing: reinstall Nyxov)",
            parts.join("; ")
        ));
    }
    let fix = match release {
        Some(r) => format!("install FFmpeg {r}"),
        None => "install a matching FFmpeg".into(),
    };
    Some(format!(
        "nyxov-daemon {} ({fix} or use the AppImage)",
        parts.join("; ")
    ))
}

#[cfg(any(not(target_os = "windows"), test))]
fn probe_portals() -> PortalInfo {
    if let Some(out) = run_cmd(
        "busctl",
        &[
            "--user",
            "introspect",
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
        ],
    ) {
        return parse_portal_interfaces(&out);
    }
    if let Some(out) = run_cmd(
        "gdbus",
        &[
            "introspect",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
        ],
    ) {
        return parse_portal_interfaces(&out);
    }
    PortalInfo {
        screencast: false,
        global_shortcuts: false,
        note: Some("unknown".into()),
    }
}

#[cfg(any(not(target_os = "windows"), test))]
const IMPL_GLOBAL_SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
#[cfg(any(not(target_os = "windows"), test))]
const GNOME_SHORTCUTS_PROVIDER: &str = "org.gnome.Settings.GlobalShortcutsProvider";

/// Whether a backend in the preferred list of this session implements
/// `GlobalShortcuts`. `None`: no portals config, so no answer.
#[cfg(any(not(target_os = "windows"), test))]
fn backend_supports_global_shortcuts(desktop: &str) -> Option<bool> {
    let env = |k: &str| env_nonempty(k);
    backend_supports_interface_in(
        desktop,
        IMPL_GLOBAL_SHORTCUTS,
        &portal_conf_dirs(&env),
        &portal_backend_dirs(&env),
    )
}

#[cfg(any(not(target_os = "windows"), test))]
fn home_dir(env: &dyn Fn(&str) -> Option<String>, rel: &str, var: &str) -> Option<PathBuf> {
    env(var)
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(rel)))
}

#[cfg(any(not(target_os = "windows"), test))]
fn split_dirs(value: Option<String>, default: &str) -> Vec<PathBuf> {
    value
        .unwrap_or_else(|| default.into())
        .split(':')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// The dirs where xdg-desktop-portal looks for `portals.conf`, in order.
#[cfg(any(not(target_os = "windows"), test))]
fn portal_conf_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.extend(home_dir(env, ".config", "XDG_CONFIG_HOME"));
    dirs.extend(split_dirs(env("XDG_CONFIG_DIRS"), "/etc/xdg"));
    dirs.push(PathBuf::from("/etc"));
    dirs.extend(home_dir(env, ".local/share", "XDG_DATA_HOME"));
    dirs.extend(split_dirs(
        env("XDG_DATA_DIRS"),
        "/usr/local/share:/usr/share",
    ));
    dirs.into_iter()
        .map(|d| d.join("xdg-desktop-portal"))
        .collect()
}

/// The dirs with the backend `.portal` files.
#[cfg(any(not(target_os = "windows"), test))]
fn portal_backend_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    split_dirs(env("XDG_DATA_DIRS"), "/usr/local/share:/usr/share")
        .into_iter()
        .map(|d| d.join("xdg-desktop-portal/portals"))
        .collect()
}

#[cfg(any(not(target_os = "windows"), test))]
fn backend_supports_interface_in(
    desktop: &str,
    interface: &str,
    conf_dirs: &[PathBuf],
    portal_dirs: &[PathBuf],
) -> Option<bool> {
    let mut names: Vec<String> = desktop
        .split(':')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "unknown")
        .map(|d| format!("{d}-portals.conf"))
        .collect();
    names.push("portals.conf".into());

    let conf_text = names.iter().find_map(|name| {
        conf_dirs
            .iter()
            .find_map(|dir| std::fs::read_to_string(dir.join(name)).ok())
    })?;
    let has_interface = |file: &Path| {
        std::fs::read_to_string(file).is_ok_and(|t| portal_file_has_interface(&t, interface))
    };
    let backends = parse_preferred_backends(&conf_text, interface)?;
    Some(backends.iter().any(|backend| {
        if backend == "*" {
            portal_dirs
                .iter()
                .filter_map(|d| std::fs::read_dir(d).ok())
                .flatten()
                .flatten()
                .any(|e| has_interface(&e.path()))
        } else {
            portal_dirs
                .iter()
                .any(|d| has_interface(&d.join(format!("{backend}.portal"))))
        }
    }))
}

#[cfg(any(not(target_os = "windows"), test))]
fn parse_preferred_backends(conf: &str, interface: &str) -> Option<Vec<String>> {
    let mut in_preferred = false;
    let mut exact = None;
    let mut default = None;
    for raw in conf.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_preferred = line == "[preferred]";
            continue;
        }
        if !in_preferred {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == interface {
            exact = Some(v.to_string());
        } else if k == "default" {
            default = Some(v.to_string());
        }
    }
    let list = exact.or(default)?;
    Some(
        list.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "none")
            .map(str::to_string)
            .collect(),
    )
}

#[cfg(any(not(target_os = "windows"), test))]
fn portal_file_has_interface(text: &str, interface: &str) -> bool {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("Interfaces="))
        .is_some_and(|rest| rest.split(';').any(|i| i.trim() == interface))
}

/// Whether the GNOME shortcuts provider (from gnome-control-center) is on
/// the session bus, owned or activatable. `None`: no tool to ask.
#[cfg(any(not(target_os = "windows"), test))]
fn gnome_provider_present() -> Option<bool> {
    let busctl = run_cmd("busctl", &["--user", "--no-pager", "list"]);
    if let Some(out) = busctl {
        return Some(bus_names_contain(&out, GNOME_SHORTCUTS_PROVIDER));
    }
    let call = |method: &str| {
        run_cmd(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                method,
            ],
        )
    };
    let owned = call("org.freedesktop.DBus.ListNames")?;
    let activatable = call("org.freedesktop.DBus.ListActivatableNames").unwrap_or_default();
    Some(
        bus_names_contain(&owned, GNOME_SHORTCUTS_PROVIDER)
            || bus_names_contain(&activatable, GNOME_SHORTCUTS_PROVIDER),
    )
}

/// True when `name` is one word of the `busctl list` or `gdbus` output.
#[cfg(any(not(target_os = "windows"), test))]
fn bus_names_contain(text: &str, name: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-'))
        .any(|w| w == name)
}

/// The `GlobalShortcuts` line of the report.
/// - `exported`: the portal exports the interface.
/// - `backend`: a backend of the session implements it (`None`: unknown).
/// - `gnome_provider`: the GNOME provider is on the bus (`None`: unknown).
#[cfg(any(not(target_os = "windows"), test))]
fn format_global_shortcuts(
    exported: bool,
    backend: Option<bool>,
    gnome_provider: Option<bool>,
    desktop: &str,
) -> String {
    let has = |name: &str| desktop.to_ascii_lowercase().split(':').any(|d| d == name);
    if !exported || backend == Some(false) {
        if desktop == "unknown" || desktop.is_empty() {
            "unavailable".into()
        } else {
            format!("not supported by {desktop}")
        }
    } else if has("gnome") && gnome_provider == Some(false) {
        "needs gnome-control-center".into()
    } else if has("hyprland") {
        "available (needs a global bind in hyprland.conf)".into()
    } else {
        "available".into()
    }
}

#[cfg(any(not(target_os = "windows"), test))]
fn parse_os_release(text: &str) -> Option<String> {
    let mut pretty = None;
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
            pretty = Some(unquote(v));
        } else if let Some(v) = line.strip_prefix("NAME=") {
            name = Some(unquote(v));
        } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
            version = Some(unquote(v));
        }
    }
    pretty.or_else(|| match (name, version) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n),
        _ => None,
    })
}

#[cfg(any(not(target_os = "windows"), test))]
fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_ver(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

fn parse_ffmpeg_version(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let rest = line.strip_prefix("ffmpeg version ").unwrap_or(line);
    Some(rest.split_whitespace().next().unwrap_or(rest).to_string())
}

fn parse_ffmpeg_encoders(text: &str) -> FfmpegEncoders {
    let [mut nvenc, mut vaapi, mut amf, mut qsv, mut software] = <[Vec<&str>; 5]>::default();

    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(flags) = parts.next() else {
            continue;
        };
        if !flags.starts_with('V') {
            continue;
        }
        let Some(name) = parts.next() else {
            continue;
        };
        let (target, label) = match name {
            "libx264" => (&mut software, "libx264"),
            "libx265" => (&mut software, "libx265"),
            _ => {
                let Some((codec, backend)) = name.split_once('_') else {
                    continue;
                };
                let target = match backend {
                    "nvenc" => &mut nvenc,
                    "vaapi" => &mut vaapi,
                    "amf" => &mut amf,
                    "qsv" => &mut qsv,
                    _ => continue,
                };
                match codec {
                    "h264" | "hevc" | "av1" => (target, codec),
                    _ => continue,
                }
            }
        };
        if !target.contains(&label) {
            target.push(label);
        }
    }
    FfmpegEncoders {
        nvenc: join_or_none(&nvenc),
        vaapi: join_or_none(&vaapi),
        amf: join_or_none(&amf),
        qsv: join_or_none(&qsv),
        software: join_or_none(&software),
    }
}

/// Dirs where libva looks for drivers.
#[cfg(any(not(target_os = "windows"), test))]
fn vaapi_driver_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut dirs = split_dirs(env("LIBVA_DRIVERS_PATH"), "");
    dirs.extend(
        [
            "/usr/lib/dri",
            "/usr/lib64/dri-nonfree",
            "/usr/lib64/dri-freeworld",
            "/usr/lib64/dri",
            "/usr/lib/x86_64-linux-gnu/dri",
        ]
        .map(PathBuf::from),
    );
    dirs
}

/// None when no Intel/AMD GPU is present, else a found/missing line with a
/// fix hint. A driver without H.264 or HEVC encoding is not "ok".
#[cfg(any(not(target_os = "windows"), test))]
fn check_vaapi_driver(
    gpus: &[GpuEntry],
    dirs: &[PathBuf],
    probes: &[EncoderProbe],
) -> Option<String> {
    let has = |files: &[&str]| {
        files
            .iter()
            .any(|f| dirs.iter().any(|d| d.join(f).is_file()))
    };
    let mut lines = Vec::new();
    for (vendor, files, fix) in [
        (
            Vendor::Intel,
            &["iHD_drv_video.so", "i965_drv_video.so"][..],
            "install intel-media-driver (Arch; Fedora: from RPM Fusion nonfree) or intel-media-va-driver-non-free (Debian/Ubuntu); older GPUs: i965-va-driver",
        ),
        (
            Vendor::Amd,
            &["radeonsi_drv_video.so"][..],
            "install mesa-va-drivers (Debian/Ubuntu), mesa-va-drivers-freeworld from RPM Fusion (Fedora) or libva-mesa-driver (Arch)",
        ),
    ] {
        if !gpus.iter().any(|g| g.gpu.vendor() == Some(vendor)) {
            continue;
        }
        let name = vendor_name(vendor);
        let answers: Vec<_> = probes
            .iter()
            .filter(|p| p.vendor == vendor)
            .filter_map(|p| p.codecs.as_ref())
            .collect();
        let missing: Vec<&str> = ["h264", "hevc"]
            .into_iter()
            .filter(|c| !answers.is_empty() && !answers.iter().any(|a| a.contains(c)))
            .collect();
        lines.push(if has(files) && missing.is_empty() {
            format!("{name} ok ({})", files.join(" / "))
        } else if has(files) {
            format!(
                "{name} INCOMPLETE (no {} encoder opens); if your GPU has one, fix: {fix}",
                missing.join(" and no ")
            )
        } else {
            format!(
                "{name} MISSING ({} not in the dri dirs; set LIBVA_DRIVERS_PATH if installed elsewhere); fix: {fix}",
                files.join(" / ")
            )
        });
    }
    (!lines.is_empty()).then(|| lines.join("; "))
}

#[cfg(any(not(target_os = "windows"), test))]
fn parse_pipewire_version(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(ver) = trimmed.rsplit("libpipewire ").next()
            && trimmed.contains("libpipewire ")
        {
            return Some(ver.trim().to_string());
        }
    }
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

#[cfg(any(not(target_os = "windows"), test))]
fn parse_portal_interfaces(text: &str) -> PortalInfo {
    PortalInfo {
        screencast: text.contains("org.freedesktop.portal.ScreenCast"),
        global_shortcuts: text.contains("org.freedesktop.portal.GlobalShortcuts"),
        note: None,
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn run_cmd(program: &str, args: &[&str]) -> Option<String> {
    run_cmd_path(Path::new(program), args)
}

fn run_cmd_path(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let stdout = output_timeout(cmd)?;
    (!stdout.trim().is_empty()).then_some(stdout)
}

/// Stdout of a command that exits successfully within 5 s.
fn output_timeout(cmd: Command) -> Option<String> {
    let out = run_child(cmd, Duration::from_secs(5)).ok()?;
    out.status.filter(|st| st.success()).map(|_| out.stdout)
}

/// What a finished or killed child left.
pub(crate) struct ChildOutput {
    pid: u32,
    /// `None`: killed after the timeout.
    pub(crate) status: Option<ExitStatus>,
    pub(crate) stdout: String,
    stderr: String,
}

/// Run `cmd` to its end. A hung driver tool is killed after `timeout`
/// instead of hanging the report.
pub(crate) fn run_child(mut cmd: Command, timeout: Duration) -> std::io::Result<ChildOutput> {
    fn read_all(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<String> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout, stderr) = (read_all(child.stdout.take()), read_all(child.stderr.take()));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    Ok(ChildOutput {
        pid: child.id(),
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn join_or_none(items: &[&str]) -> String {
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

#[cfg(any(not(target_os = "windows"), test))]
fn yes_no(b: bool) -> &'static str {
    if b { "available" } else { "unavailable" }
}

const LOG_TAIL_LINES: usize = 300;

const FILE_LOG_LINES: usize = 5000;

/// `nyxov doctor report`: the paste-ready block plus everything a bug
/// report needs, with names, paths and addresses redacted once at the end.
/// Writes `nyxov-report-<time>.txt` (Desktop, else here) unless `stdout`.
pub fn run_full(stdout: bool) -> Result<(), String> {
    let text = redact(&full_report(), &doctor_identity());
    if stdout {
        crate::end_on_closed_pipe();
        print!("{text}");
        return Ok(());
    }
    let name = format!(
        "nyxov-report-{}.txt",
        jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S")
    );
    let desktop = env_nonempty(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|h| PathBuf::from(h).join("Desktop"))
        .filter(|d| d.is_dir());
    let path = desktop.unwrap_or_default().join(name);
    nyxov_core::config::private_options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("Report written to {}", path.display());
    Ok(())
}

/// The encoder test takes about a minute on a slow PC.
const TEST_TIMEOUT: Duration = Duration::from_secs(120);

/// `nyxov doctor` and `nyxov doctor fast`: the system lines that a report about an encoder
/// needs, the checks of the running daemon, then the result of
/// `nyxov-daemon --self-test`. That runs in a process of its own, so a
/// driver that crashes is a result too.
pub fn run_test(daemon: &Path, full: bool) -> Result<(), String> {
    let identity = doctor_identity();
    let head = if full {
        collect().format_human()
    } else {
        test_header()
    };
    crate::selfcheck::show(redact(&head, &identity).trim_end());
    let mut checks = Checks::new(identity.clone());
    crate::selfcheck::live(&mut checks, &ipc::socket_path(), daemon);

    if full {
        encoders(&mut checks, daemon, &identity);
    }
    let (text, ok) = checks.result();
    crate::selfcheck::show(&format!("\n{text}"));
    if !ok {
        // The line above is the last one.
        std::process::exit(1);
    }
    Ok(())
}

/// Test the video encoders in a process of the daemon program.
fn encoders(checks: &mut Checks, daemon: &Path, identity: &Identity) {
    crate::selfcheck::show("\nTesting the video encoders. This can take a minute.");
    let mut cmd = Command::new(daemon);
    cmd.arg("--self-test").env("NYXOV_LOG", "warn");
    match run_child(cmd, TEST_TIMEOUT) {
        Ok(out) => {
            checks.encoder_lines(&out.stdout);
            if let Err(why) = test_end(out.status) {
                // The lines of the test have its own failures.
                if out.status.and_then(|s| s.code()) != Some(1) {
                    checks.add(Mark::Fail, "Encoders", &why);
                }
                if !out.stderr.trim().is_empty() {
                    let log = format!("Log:\n{}", tail_lines(&out.stderr, 40));
                    crate::selfcheck::show(&redact(&log, identity));
                }
            }
            remove_test_files(out.pid);
        }
        Err(e) => {
            let why = format!("cannot start {}: {e}", daemon.display());
            checks.add(Mark::Fail, "Encoders", &why);
        }
    }
}

/// How the test process ended. 0 and 1 are its own results.
fn test_end(status: Option<ExitStatus>) -> Result<(), String> {
    match status {
        Some(st) if st.success() => Ok(()),
        Some(st) if st.code() == Some(1) => Err("Result: a check failed.".into()),
        Some(st) => Err(format!(
            "Result: the test process crashed ({st}), most likely in the graphics driver, \
             at the codec after the last line above."
        )),
        None => Err(format!(
            "Result: the test did not end in {} s and was stopped, \
             at the codec after the last line above.",
            TEST_TIMEOUT.as_secs()
        )),
    }
}

/// Remove the temp folders of the test process `pid`. It does that itself,
/// but not when it crashed or was killed.
fn remove_test_files(pid: u32) {
    let prefix = format!("nyxov-shrink-{pid}-");
    for e in std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn test_header() -> String {
    let report = collect();
    let mut out = format!(
        "Nyxov test\nNyxov: {}\nOS: {}, kernel {}\n",
        report.nyxov_version, report.distro, report.kernel
    );
    for g in gpu::probe_system() {
        let _ = writeln!(
            out,
            "GPU: {} ({}), driver {}",
            gpu::gpu_name(&g).unwrap_or_else(|| "unknown".into()),
            g.pci_id(),
            gpu::driver_version((g.vendor_id, g.device_id))
        );
    }
    if let Some(v) = &report.vaapi_driver {
        let _ = writeln!(out, "VA-API driver: {v}");
    }
    for line in report.nvidia.iter().chain(&report.gpu_health) {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "FFmpeg: {}", report.ffmpeg_version);
    out
}

fn report_header() -> String {
    format!(
        "Nyxov report\nNyxov {}\nOS: {} {}\nTime: {}\n\
         Names, paths and addresses are replaced with <user>, <host>, ~, <ip>\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S %:z"),
    )
}

/// The log of `name` with its `.old` file before it, newest last.
fn full_log(state: &Path, name: &str) -> String {
    let cur = state.join(name);
    let old = cur.with_extension("log.old");
    let both = [old, cur]
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    tail_lines(&both, FILE_LOG_LINES)
}

fn crash_dumps(state: &Path) -> String {
    let mut sizes: Vec<(String, u64)> = std::fs::read_dir(state.join("crashes"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let ext = e
                .path()
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("dmp")
                .to_string();
            let size = e.metadata().map_or(0, |m| m.len());
            (ext, size / 1024)
        })
        .collect();
    sizes.sort();
    if sizes.is_empty() {
        return "none".into();
    }
    let mut lines: Vec<String> = sizes
        .into_iter()
        .enumerate()
        .map(|(i, (ext, kib))| format!("dump-{}.{ext} ({kib} KiB)", i + 1))
        .collect();
    lines.push(
        "Dump contents are not included (they hold raw memory); share them privately on request."
            .into(),
    );
    lines.join("\n")
}

fn doctor_identity() -> Identity {
    let dir = Config::load(&config::config_path())
        .unwrap_or_default()
        .resolved_save_dir();
    Identity::detect().with_save_dir(&dir)
}

fn full_report() -> String {
    // The app asks for the short form (it adds the clip section itself).
    let extended = env_nonempty("NYXOV_REPORT_NO_CLIP").is_none();
    let mut out = if extended {
        report_header() + "\n"
    } else {
        String::new()
    };
    out += &collect().format_paste_ready();
    let state = config::state_dir();
    let log = read_tail(&state.join("nyxov-daemon.log"), LOG_TAIL_LINES);
    let line_with = |needle: &str, missing: &str| {
        log.lines()
            .rev()
            .find(|l| l.contains(needle))
            .unwrap_or(missing)
            .to_string()
    };
    section(&mut out, "System", &system_summary());
    section(&mut out, "GPU live", &gpu_live());
    section(
        &mut out,
        "Capture and drops",
        &format!(
            "{}\n{}",
            // The pipeline line, not the config dump (it holds `capture: Desktop`).
            line_with(
                "pipeline: capture: ",
                "capture: no pipeline line in the log tail"
            ),
            line_with("frames dropped in the last", "drops: none in the log tail")
        ),
    );
    let cfg = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_else(|_| "missing".into());
    section(&mut out, "config.toml", &cfg(config::config_path()));
    section(&mut out, "ui.toml", &cfg(config::ui_path()));
    let crash = std::fs::read_to_string(state.join("last-crash.toml"));
    section(
        &mut out,
        "last-crash.toml",
        crash.as_deref().unwrap_or("none"),
    );
    // The app adds this section itself with its FFmpeg libs.
    if env_nonempty("NYXOV_REPORT_NO_CLIP").is_none() {
        section(&mut out, "Newest clip", &newest_clip_summary());
    }
    if extended {
        let active = nyxov_core::debug::active();
        let active = if active.is_empty() {
            "none".into()
        } else {
            active.join("\n")
        };
        section(&mut out, "Debug modes", &active);
        section(&mut out, "Crash dumps", &crash_dumps(&state));
        section(
            &mut out,
            "Daemon log (last 5000 lines)",
            &full_log(&state, "nyxov-daemon.log"),
        );
        section(
            &mut out,
            "UI log (last 5000 lines)",
            &full_log(&state, "nyxov-ui.log"),
        );
    } else {
        section(&mut out, "Daemon log (last 300 lines)", &log);
    }
    out
}

fn section(out: &mut String, title: &str, body: &str) {
    let _ = writeln!(out, "\n## {title}\n```text\n{}\n```", body.trim_end());
}

fn read_tail(path: &Path, n: usize) -> String {
    let text = std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    tail_lines(&text, n)
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return "no log".into();
    }
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn system_summary() -> String {
    let mut s = String::new();
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    #[cfg(not(target_os = "windows"))]
    {
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let model = info
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split_once(':'))
            .map_or("unknown", |(_, v)| v.trim());
        let _ = writeln!(s, "CPU: {model}, {cores} threads");
        let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let _ = writeln!(s, "Load: {}", load.trim());
        let mem = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let kb = |key: &str| {
            mem.lines()
                .find_map(|l| {
                    l.strip_prefix(key)?
                        .trim()
                        .strip_suffix("kB")?
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
                .map_or("?".into(), |v| format!("{} MiB", v / 1024))
        };
        let _ = writeln!(
            s,
            "RAM: {} total, {} available",
            kb("MemTotal:"),
            kb("MemAvailable:")
        );
    }
    #[cfg(target_os = "windows")]
    {
        let model = env_nonempty("PROCESSOR_IDENTIFIER").unwrap_or_else(|| "unknown".into());
        let _ = writeln!(s, "CPU: {model}, {cores} threads");
        let hags = run_cmd(
            "reg",
            &[
                "query",
                r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
                "/v",
                "HwSchMode",
            ],
        )
        .and_then(|o| o.split_whitespace().last().map(str::to_string))
        .map_or("unknown", |v| match v.as_str() {
            "0x2" => "on",
            "0x1" => "off",
            _ => "unknown",
        });
        let _ = writeln!(s, "HAGS: {hags}");
    }
    s
}

fn gpu_live() -> String {
    run_cmd(
        "nvidia-smi",
        &[
            "--query-gpu=name,driver_version,utilization.gpu,utilization.encoder,encoder.stats.sessionCount,temperature.gpu,clocks.gr,power.draw",
            "--format=csv",
        ],
    )
    .unwrap_or_else(|| "nvidia-smi not available".into())
}

/// The newest clip under the save folder (one game folder deep), shown
/// with `ffprobe` when it is installed. Filenames and game folders are
/// scrubbed so bug reports do not leak clip titles or installed games.
fn newest_clip_summary() -> String {
    let dir = Config::load(&config::config_path())
        .unwrap_or_default()
        .resolved_save_dir();
    let Some(clip) = newest_clip(&dir, 2) else {
        return "no clip in <save_dir>".into();
    };
    let ext = clip.extension().and_then(|s| s.to_str()).unwrap_or("clip");
    let args = [
        "-v",
        "error",
        "-show_entries",
        "stream=index,codec_type,codec_name,width,height,r_frame_rate,pix_fmt,color_space,color_transfer,color_primaries,color_range,start_time,duration:format=duration",
        "-of",
        "compact=p=0",
    ];
    let mut cmd = Command::new("ffprobe");
    cmd.args(args).arg(&clip);
    let probe = output_timeout(cmd).unwrap_or_else(|| "ffprobe not available".into());
    format!("<save_dir>/<clip>.{ext}\n{probe}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[cfg(unix)]
    #[test]
    fn the_nvidia_module_and_its_firmware() {
        let open = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.85.02";
        let gpu = "Model: \t NVIDIA GeForce RTX 2060\nGPU Firmware: \t 620.85.02\n";
        assert_eq!(
            nvidia_module_line(open, gpu),
            "NVIDIA kernel module: open, GPU firmware (GSP): 620.85.02"
        );
        let closed = "NVRM version: NVIDIA UNIX x86_64 Kernel Module  580.1";
        assert_eq!(
            nvidia_module_line(closed, "GPU Firmware: \t N/A\n"),
            "NVIDIA kernel module: closed, GPU firmware (GSP): off"
        );
        assert!(nvidia_module_line(closed, "").ends_with("unknown"));
    }

    #[test]
    fn the_test_result_tells_a_crash_from_a_failed_check() {
        let sh = |script: &str, timeout| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            run_child(cmd, timeout).unwrap()
        };
        let long = Duration::from_secs(10);
        let ok = sh("echo line; echo log >&2", long);
        assert_eq!(
            (ok.stdout.as_str(), ok.stderr.as_str()),
            ("line\n", "log\n")
        );
        assert_eq!(test_end(ok.status), Ok(()));
        let failed = sh("echo line; exit 1", long);
        assert_eq!(failed.stdout, "line\n");
        assert!(
            test_end(failed.status)
                .unwrap_err()
                .contains("check failed")
        );
        let crashed = sh("echo line; kill -SEGV $$", long);
        assert_eq!(crashed.stdout, "line\n", "the lines before the crash stay");
        assert!(test_end(crashed.status).unwrap_err().contains("crashed"));
        let hung = sh("exec sleep 10", Duration::from_millis(100));
        assert!(test_end(hung.status).unwrap_err().contains("did not end"));
    }

    #[test]
    fn log_tail_keeps_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("l.log");
        std::fs::write(&p, "1\n2\n3\n").unwrap();
        assert_eq!(read_tail(&p, 2), "2\n3");
    }

    #[test]
    fn parses_os_release() {
        let input = "NAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\nPRETTY_NAME=\"Ubuntu 26.04 LTS\"\n";
        assert_eq!(parse_os_release(input).as_deref(), Some("Ubuntu 26.04 LTS"));
    }

    #[test]
    fn parses_ffmpeg_version_and_encoders() {
        let ver = "ffmpeg version 8.0.1 Copyright (c) 2000-2025\nbuilt with gcc 15\n";
        assert_eq!(parse_ffmpeg_version(ver).as_deref(), Some("8.0.1"));

        let enc = "\
 V....D libx264              libx264 H.264 / AVC
 V..... h264_nvenc           NVIDIA NVENC H.264 encoder
 V..... hevc_vaapi           H.265/HEVC (VAAPI)
 V..... h264_amf             AMD AMF H.264 Encoder
 V..... av1_amf              AMD AMF AV1 Encoder
 V..... h264_qsv             H.264 (Intel Quick Sync Video)
 V..... hevc_qsv             HEVC (Intel Quick Sync Video)
 V..... vp9_qsv              VP9 (Intel Quick Sync Video)
 A..... libopus              libopus Opus
";
        let e = parse_ffmpeg_encoders(enc);
        assert_eq!(e.nvenc, "h264");
        assert_eq!(e.vaapi, "hevc");
        assert_eq!(e.amf, "h264, av1");
        assert_eq!(e.qsv, "h264, hevc");
        assert_eq!(e.software, "libx264");
        assert_eq!(parse_ffmpeg_encoders("").amf, "none");
    }

    fn gpu_entry(vendor_id: u16) -> GpuEntry {
        GpuEntry {
            card: "card0".into(),
            gpu: PciGpu {
                vendor_id,
                device_id: 0x1234,
                vram_bytes: None,
            },
            driver: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_gpu_with_missing_pcie_lanes_is_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |card: &str| GpuEntry {
            card: card.into(),
            ..gpu_entry(0x10de)
        };
        // Each hop: (lanes now, lanes at most), from the CPU to the card.
        let lines = |card: &str, hops: &[(&str, &str)]| {
            let mut dev = dir.path().join(card).join("pci0000:00");
            for (i, (now, max)) in hops.iter().enumerate() {
                dev = dev.join(format!("0000:0{i}:00.0"));
                std::fs::create_dir_all(&dev).unwrap();
                std::fs::write(dev.join("current_link_width"), format!("{now}\n")).unwrap();
                std::fs::write(dev.join("max_link_width"), format!("{max}\n")).unwrap();
            }
            let drm = dir.path().join("drm").join(card);
            std::fs::create_dir_all(&drm).unwrap();
            std::os::unix::fs::symlink(&dev, drm.join("device")).unwrap();
            pcie_link_lines(&dir.path().join("drm"), &[entry(card)])
        };
        let loose = lines("card0", &[("4", "16"), ("4", "16")]);
        assert!(loose[0].starts_with("Warning: card0 uses 4 of 16 PCIe lanes."));
        assert!(lines("card1", &[("16", "16"), ("16", "16")]).is_empty());
        // The slot has 4 lanes: nothing is loose.
        assert!(lines("card2", &[("4", "4"), ("4", "16")]).is_empty());
        // AMD: the card talks to its own bridge with all lanes, the slot is above.
        let amd = lines(
            "card3",
            &[("8", "16"), ("8", "16"), ("16", "16"), ("16", "16")],
        );
        assert!(amd[0].contains("8 of 16"));
        // Asleep: the driver of a laptop GPU reports nonsense.
        assert!(lines("card4", &[("0", "16"), ("63", "63")]).is_empty());
        assert!(pcie_link_lines(dir.path(), &[entry("card9")]).is_empty());
    }

    #[test]
    fn gpu_errors_of_the_kernel_log() {
        assert!(gpu_error_lines("").is_empty());
        let log = "\
2026-12-20T10:00:00+01:00 mypc kernel: NVRM: Xid (PCI:0000:26:00): 31, pid=1, name=game
2026-12-22T10:00:00+01:00 mypc kernel: NVRM: Xid (PCI:0000:26:00): 31, pid=1, name=game
2026-12-23T10:00:00+01:00 mypc kernel: amdgpu 0000:03:00.0: amdgpu: GPU reset begin!";
        assert_eq!(
            gpu_error_lines(log),
            [
                "GPU errors in the last 7 days: Xid 31 (2x, last 2026-12-22), amdgpu reset (1x, last 2026-12-23)"
            ]
        );
        let lost = gpu_error_lines(
            "2026-12-24T15:05:14+01:00 mypc kernel: NVRM: Xid (PCI:0000:26:00): 79, GPU has fallen off the bus.",
        );
        assert!(
            lost[0].starts_with(
                "Warning: the PC lost the connection to the graphics card on 2026-12-24"
            )
        );
        assert_eq!(lost.len(), 2);
        assert!(!lost.concat().contains("mypc"));
    }

    #[test]
    fn nvidia_lines_report_and_warn() {
        assert!(nvidia_lines(None, None, "wayland").is_empty());
        let ok = nvidia_lines(Some("580.95.05"), Some("Y"), "wayland");
        assert_eq!(ok.len(), 2);
        let bad = nvidia_lines(Some("525.1.0"), Some("N"), "wayland");
        assert_eq!(bad.len(), 3);
        assert_eq!(nvidia_lines(None, Some("N"), "x11").len(), 1);
    }

    #[test]
    fn checks_vaapi_driver_per_gpu_vendor() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = vec![dir.path().to_path_buf()];
        let intel = [gpu_entry(0x8086)];
        let amd = [gpu_entry(0x1002)];

        assert_eq!(check_vaapi_driver(&[gpu_entry(0x10de)], &dirs, &[]), None);
        let missing = check_vaapi_driver(&intel, &dirs, &[]).unwrap();
        assert!(missing.contains("MISSING") && missing.contains("intel-media-va-driver-non-free"));
        assert!(
            check_vaapi_driver(&amd, &dirs, &[])
                .unwrap()
                .contains("MISSING")
        );

        std::fs::write(dir.path().join("i965_drv_video.so"), b"").unwrap();
        assert!(
            check_vaapi_driver(&intel, &dirs, &[])
                .unwrap()
                .contains("ok")
        );
        assert!(
            check_vaapi_driver(&amd, &dirs, &[])
                .unwrap()
                .contains("MISSING")
        );
        std::fs::write(dir.path().join("radeonsi_drv_video.so"), b"").unwrap();
        assert!(check_vaapi_driver(&amd, &dirs, &[]).unwrap().contains("ok"));

        // The Mesa of Fedora has the file, but only AV1.
        let probe = |answer| EncoderProbe {
            vendor: Vendor::Amd,
            codecs: Some(probed_codecs(answer)),
            too_old: None,
        };
        let av1 = [probe(
            "probe\nh264=false\nhevc=false\nav1=true\nmax_bframes=0\n",
        )];
        let line = check_vaapi_driver(&amd, &dirs, &av1).unwrap();
        assert!(
            line.contains("INCOMPLETE") && line.contains("mesa-va-drivers-freeworld"),
            "{line}"
        );
        let all = [probe(
            "probe\nh264=true\nhevc=true\nav1=false\nmax_bframes=0\n",
        )];
        assert!(
            check_vaapi_driver(&amd, &dirs, &all)
                .unwrap()
                .contains("ok")
        );
    }

    #[test]
    fn the_cpu_warning_names_the_driver_that_ffmpeg_needs() {
        let mut probe = EncoderProbe {
            vendor: Vendor::Nvidia,
            codecs: Some(probed_codecs("")),
            too_old: Some("Required: 13.1 Found: 13.0".into()),
        };
        assert!(no_encoder_opens(std::slice::from_ref(&probe)));
        assert!(cpu_warning(std::slice::from_ref(&probe)).contains("Required: 13.1 Found: 13.0"));
        // A crashed probe says nothing.
        probe.codecs = None;
        assert!(!no_encoder_opens(&[probe]));
        assert!(!no_encoder_opens(&[]));
    }

    #[test]
    fn vaapi_driver_dirs_include_env_path_first() {
        let env = |k: &str| (k == "LIBVA_DRIVERS_PATH").then(|| "/opt/dri".to_string());
        let dirs = vaapi_driver_dirs(&env);
        assert_eq!(dirs[0], PathBuf::from("/opt/dri"));
        assert!(dirs.contains(&PathBuf::from("/usr/lib64/dri")));
        assert!(dirs.contains(&PathBuf::from("/usr/lib64/dri-nonfree")));
    }

    const LDCONFIG: &str = "1234 libs found in cache `/etc/ld.so.cache'
\tlibavcodec.so.63 (libc6,x86-64) => /usr/lib/libavcodec.so.63
\tlibavcodec.so.62 (libc6,x86-64) => /usr/lib/libavcodec.so.62
\tlibavcodec.so.62 (libc6) => /usr/lib32/libavcodec.so.62
\tlibavformat.so.62 (libc6,x86-64) => /usr/lib/libavformat.so.62
\tlibavutil.so.60 (libc6,x86-64) => /usr/lib/libavutil.so.60
\tlibavcodec_extra.so.1 (libc6,x86-64) => /usr/lib/x
\tlibpipewire-0.3.so.0 (libc6,x86-64) => /usr/lib/libpipewire-0.3.so.0
\tlibz.so.1 (libc6,x86-64) => /usr/lib/libz.so.1
";

    #[test]
    fn parses_ldconfig_and_builds_the_ffmpeg_line() {
        let libs = parse_ldconfig(LDCONFIG);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(libs.len(), 5);
        }
        assert!(libs.contains(&"libpipewire-0.3.so.0".to_string()));
        assert_eq!(newest_soname(&libs, "libavcodec"), Some("libavcodec.so.63"));
        let line = ffmpeg_libs_line(&libs).unwrap();
        assert!(line.starts_with("libavcodec.so.63 (FFmpeg 9), libavformat.so.62, "));
        assert!(line.ends_with("libswscale missing, libswresample missing"));
        assert_eq!(ffmpeg_libs_line(&[]), None);
    }

    #[test]
    fn maps_avcodec_majors_to_ffmpeg_releases() {
        assert_eq!(ffmpeg_release(60), Some(6));
        assert_eq!(ffmpeg_release(61), Some(7));
        assert_eq!(ffmpeg_release(62), Some(8));
        assert_eq!(ffmpeg_release(63), Some(9));
        assert_eq!(ffmpeg_release(64), None);
        assert_eq!(avcodec_release("libavcodec.so.62"), Some(8));
        assert_eq!(avcodec_release("libavutil.so.60"), None);
    }

    #[test]
    fn reports_the_bundled_ffmpeg() {
        let ldd = "\tlibavcodec-nyxov.so.63 => /usr/bin/../lib/nyxov/libavcodec-nyxov.so.63 (0x00007f)\n\
\tlibz.so.1 => /usr/lib/libz.so.1 (0x00007f)\n";
        assert_eq!(
            bundled_line(ldd).as_deref(),
            Some("libavcodec-nyxov.so.63 (FFmpeg 9), bundled in /usr/bin/../lib/nyxov")
        );
        assert_eq!(
            bundled_line("\tlibavcodec.so.62 => /usr/lib/libavcodec.so.62\n"),
            None
        );
        let missing = "\tlibavcodec-nyxov.so.63 => not found\n";
        assert_eq!(
            ffmpeg_mismatch(missing, &[]).as_deref(),
            Some(
                "nyxov-daemon needs libavcodec-nyxov.so.63 (the bundled FFmpeg is missing: reinstall Nyxov)"
            )
        );
        let image = vec!["libavcodec-nyxov.so.63".to_string()];
        assert_eq!(
            newest_soname(&image, "libavcodec"),
            Some("libavcodec-nyxov.so.63")
        );
        assert!(is_av_lib("libswscale-nyxov.so.10"));
        assert!(!is_av_lib("libavcodec-other.so.1"));
    }

    #[test]
    fn reports_missing_daemon_libraries() {
        let ldd = "\tlinux-vdso.so.1 (0x00007ffc)\n\
\tlibavcodec.so.62 => not found\n\
\tlibavutil.so.60 => /usr/lib/libavutil.so.60 (0x00007f)\n\
\tlibfoo.so.1 => not found\n";
        let libs = parse_ldconfig(LDCONFIG);
        let libs: Vec<String> = libs
            .into_iter()
            .filter(|n| n != "libavcodec.so.62")
            .collect();
        assert_eq!(
            ffmpeg_mismatch(ldd, &libs).as_deref(),
            Some(
                "nyxov-daemon needs libavcodec.so.62, system has libavcodec.so.63 (install FFmpeg 8 or use the AppImage)"
            )
        );
        assert_eq!(
            ffmpeg_mismatch(ldd, &[]).as_deref(),
            Some(
                "nyxov-daemon needs libavcodec.so.62, system has no such library (install FFmpeg 8 or use the AppImage)"
            )
        );
        assert_eq!(
            ffmpeg_mismatch("\tlibavutil.so.60 => /x (0x1)\n", &libs),
            None
        );
    }

    #[test]
    fn parses_pipewire_version() {
        let out = "pipewire\nCompiled with libpipewire 1.4.1\nLinked with libpipewire 1.4.1\n";
        assert_eq!(parse_pipewire_version(out).as_deref(), Some("1.4.1"));
    }

    #[test]
    fn parses_portal_interfaces() {
        let busctl_out = "org.freedesktop.portal.ScreenCast interface -\n";
        let info = parse_portal_interfaces(busctl_out);
        assert!(info.screencast);
        assert!(!info.global_shortcuts);
    }

    #[test]
    fn checks_global_shortcuts_backend_from_portals_conf() {
        let dir = tempfile::tempdir().unwrap();
        let conf_dir = dir.path().join("conf");
        let other_dir = dir.path().join("other");
        let portal_dir = dir.path().join("portals");
        for d in [&conf_dir, &other_dir, &portal_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            conf_dir.join("sway-portals.conf"),
            "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.ScreenCast=wlr\n",
        )
        .unwrap();
        std::fs::write(
            other_dir.join("kde-portals.conf"),
            "[preferred]\ndefault=kde\n",
        )
        .unwrap();
        std::fs::write(conf_dir.join("portals.conf"), "[preferred]\ndefault=kde\n").unwrap();
        std::fs::write(
            portal_dir.join("gtk.portal"),
            "[portal]\nInterfaces=org.freedesktop.impl.portal.FileChooser;\n",
        )
        .unwrap();
        std::fs::write(
            portal_dir.join("kde.portal"),
            "[portal]\nInterfaces=org.freedesktop.impl.portal.GlobalShortcuts;\n",
        )
        .unwrap();

        let confs = [conf_dir.clone(), other_dir.clone()];
        let ports = [portal_dir.clone()];
        let check =
            |desktop| backend_supports_interface_in(desktop, IMPL_GLOBAL_SHORTCUTS, &confs, &ports);
        assert_eq!(check("sway"), Some(false));
        // A name file in a later dir wins over `portals.conf` in an earlier dir.
        assert_eq!(check("KDE"), Some(true));
        assert_eq!(check("unknown:sway"), Some(false));
        assert_eq!(check("GNOME"), Some(true));
        assert_eq!(
            backend_supports_interface_in("sway", IMPL_GLOBAL_SHORTCUTS, &[], &ports),
            None
        );
    }

    #[test]
    fn wildcard_backend_needs_one_portal_file_with_the_interface() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("portals.conf"), "[preferred]\ndefault=*\n").unwrap();
        let portals = dir.path().join("portals");
        std::fs::create_dir_all(&portals).unwrap();
        std::fs::write(
            portals.join("gtk.portal"),
            "[portal]\nInterfaces=org.freedesktop.impl.portal.FileChooser;\n",
        )
        .unwrap();
        let confs = [dir.path().to_path_buf()];
        let ports = [portals.clone()];
        assert_eq!(
            backend_supports_interface_in("x", IMPL_GLOBAL_SHORTCUTS, &confs, &ports),
            Some(false)
        );
        std::fs::write(
            portals.join("kde.portal"),
            "[portal]\nInterfaces=org.freedesktop.impl.portal.GlobalShortcuts;\n",
        )
        .unwrap();
        assert_eq!(
            backend_supports_interface_in("x", IMPL_GLOBAL_SHORTCUTS, &confs, &ports),
            Some(true)
        );
    }

    #[test]
    fn builds_the_xdg_portal_dir_lists() {
        let env = |k: &str| match k {
            "XDG_CONFIG_HOME" => Some("/c".to_string()),
            "XDG_CONFIG_DIRS" => Some("/e1:/e2".to_string()),
            "XDG_DATA_DIRS" => Some("/d1:/d2".to_string()),
            "HOME" => Some("/h".to_string()),
            _ => None,
        };
        let want: Vec<PathBuf> = ["/c", "/e1", "/e2", "/etc", "/h/.local/share", "/d1", "/d2"]
            .iter()
            .map(|d| PathBuf::from(d).join("xdg-desktop-portal"))
            .collect();
        assert_eq!(portal_conf_dirs(&env), want);
        assert_eq!(
            portal_backend_dirs(&env),
            [
                PathBuf::from("/d1/xdg-desktop-portal/portals"),
                PathBuf::from("/d2/xdg-desktop-portal/portals")
            ]
        );
        let none = |k: &str| (k == "HOME").then(|| "/h".to_string());
        let dirs = portal_conf_dirs(&none);
        assert_eq!(dirs[0], PathBuf::from("/h/.config/xdg-desktop-portal"));
        assert_eq!(dirs[1], PathBuf::from("/etc/xdg/xdg-desktop-portal"));
        assert!(dirs.contains(&PathBuf::from("/usr/share/xdg-desktop-portal")));
    }

    #[test]
    fn finds_the_gnome_provider_in_bus_names() {
        let busctl =
            "NAME  PID PROCESS\norg.gnome.Settings.GlobalShortcutsProvider - - (activatable)\n";
        assert!(bus_names_contain(busctl, GNOME_SHORTCUTS_PROVIDER));
        let gdbus = "(['org.freedesktop.DBus', 'org.gnome.Settings'],)";
        assert!(!bus_names_contain(gdbus, GNOME_SHORTCUTS_PROVIDER));
    }

    #[test]
    fn formats_global_shortcuts_per_desktop() {
        let f = format_global_shortcuts;
        assert_eq!(f(true, Some(true), None, "KDE"), "available");
        assert_eq!(f(true, None, None, "KDE"), "available");
        assert_eq!(f(true, Some(false), None, "sway"), "not supported by sway");
        assert_eq!(f(false, None, None, "sway"), "not supported by sway");
        assert_eq!(f(false, None, None, "unknown"), "unavailable");
        assert_eq!(
            f(true, Some(true), Some(false), "ubuntu:GNOME"),
            "needs gnome-control-center"
        );
        assert_eq!(f(true, Some(true), Some(true), "GNOME"), "available");
        assert_eq!(
            f(true, Some(true), None, "Hyprland"),
            "available (needs a global bind in hyprland.conf)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn probes_drm_with_driver_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let card0 = dir.path().join("card0/device");
        std::fs::create_dir_all(&card0).unwrap();
        std::fs::write(card0.join("vendor"), "0x10de\n").unwrap();
        std::fs::write(card0.join("device"), "0x1f08\n").unwrap();
        let driver_target = dir.path().join("drivers/nvidia");
        std::fs::create_dir_all(&driver_target).unwrap();
        symlink(&driver_target, card0.join("driver")).unwrap();

        let entries = probe_drm_with_drivers(dir.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].card, "card0");
        assert_eq!(entries[0].gpu.pci_id(), "10de:1f08");
        assert_eq!(entries[0].driver.as_deref(), Some("nvidia"));
    }

    #[test]
    fn paste_ready_report_contains_all_sections_and_no_personal_data() {
        let report = DoctorReport {
            nyxov_version: "0.1.0".into(),
            distro: "CachyOS".into(),
            kernel: "7.3.8-1-cachyos".into(),
            desktop: "KDE".into(),
            session: "wayland".into(),
            gpus: vec!["card0: 10de:1f08 (nvidia)".into()],
            profile: "nvidia/turing (hevc, vbr)".into(),
            encoder_backend: "nvenc".into(),
            encoder_warning: None,
            ffmpeg_version: "8.0.1".into(),
            ffmpeg_encoders: Some(FfmpegEncoders {
                nvenc: "h264, hevc".into(),
                vaapi: "none".into(),
                amf: "none".into(),
                qsv: "none".into(),
                software: "libx264, libx265".into(),
            }),
            pipewire_version: Some("1.4.1".into()),
            portal_screencast: Some("available".into()),
            portal_global_shortcuts: Some("available".into()),
            daemon_status: "not running".into(),
            vaapi_driver: None,
            nvidia: Vec::new(),
            gpu_health: Vec::new(),
            direct_capture: None,
        };
        let text = report.format_paste_ready();
        assert!(text.contains("Nyxov: 0.1.0"));
        #[cfg(target_os = "windows")]
        assert!(text.contains("FFmpeg encoders: nvenc=[h264, hevc], amf=[none], qsv=[none], software=[libx264, libx265]"));
        #[cfg(not(target_os = "windows"))]
        assert!(text.contains(
            "FFmpeg encoders: nvenc=[h264, hevc], vaapi=[none], software=[libx264, libx265]"
        ));
        assert!(text.contains("PipeWire: 1.4.1"));
        assert!(text.contains("Portals: ScreenCast=available, GlobalShortcuts=available"));
        assert!(!text.contains("/home/"));
        assert!(!text.contains("Warning:"));
        let cpu = DoctorReport {
            encoder_backend: "software (libx264)".into(),
            encoder_warning: Some("costs game FPS".into()),
            ..report
        };
        let text = cpu.format_paste_ready();
        assert!(text.contains("Encoder backend: software (libx264)\nWarning: costs game FPS\n"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn direct_capture_line_says_direct_or_why_not() {
        use nyxov_core::ipc::PortalReason;
        let missing = || Err(Failure::NotSetUp);
        assert_eq!(direct_line(false, None, missing()).1, "off");
        // Off in Nyxov, but any program can still start the helper.
        assert_eq!(direct_line(false, None, Ok(())).0, "WARN");
        let off = Some(DirectCapture::Off);
        assert_eq!(
            direct_line(false, off, Err(Failure::OtherTerminal)).0,
            "WARN"
        );
        assert_eq!(
            direct_line(true, Some(DirectCapture::Active), Ok(())).0,
            "OK"
        );
        assert_eq!(direct_line(true, None, Ok(())).0, "OK");
        let (tag, text) = direct_line(true, None, missing());
        assert!(tag == "WARN" && text.contains("not set up"), "{text}");
        let hdr = DirectCapture::Portal(PortalReason::Hdr);
        let (tag, text) = direct_line(true, Some(hdr), Ok(()));
        assert!(tag == "WARN" && text.contains("HDR"), "{text}");
    }

    #[test]
    fn parses_windows_ver_and_strips_blank_lines() {
        let out = "\r\nMicrosoft Windows [Version 10.0.22631.4460]\r\n";
        assert_eq!(
            parse_windows_ver(out).as_deref(),
            Some("Microsoft Windows [Version 10.0.22631.4460]")
        );
        assert_eq!(parse_windows_ver("\r\n   \r\n"), None);
    }

    #[test]
    fn finds_bundled_ffmpeg_dlls_next_to_exe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("avcodec-62.dll"), b"").unwrap();
        std::fs::write(dir.path().join("avformat-62.dll"), b"").unwrap();
        std::fs::write(dir.path().join("SDL3.dll"), b"").unwrap();
        let find = |lib| find_bundled_ffmpeg_dlls(dir.path(), lib);
        assert_eq!(find("avcodec"), vec!["avcodec-62.dll"]);
        assert!(find("avutil").is_empty());

        let empty = tempfile::tempdir().unwrap();
        assert!(find_bundled_ffmpeg_dlls(empty.path(), "avcodec").is_empty());
    }

    #[test]
    fn windows_report_omits_linux_sections_and_unqueried_encoders() {
        let report = DoctorReport {
            nyxov_version: "0.1.0".into(),
            distro: "Windows".into(),
            kernel: "Microsoft Windows [Version 10.0.22631.4460]".into(),
            desktop: "Windows".into(),
            session: "win32".into(),
            gpus: vec!["gpu0: 10de:2684 (dxgi)".into()],
            profile: "nvidia/ada (hevc, vbr)".into(),
            encoder_backend: "nvenc".into(),
            encoder_warning: None,
            ffmpeg_version: "bundled (avcodec-62.dll)".into(),
            ffmpeg_encoders: None,
            pipewire_version: None,
            portal_screencast: None,
            portal_global_shortcuts: None,
            daemon_status: "not running".into(),
            vaapi_driver: None,
            nvidia: Vec::new(),
            gpu_health: Vec::new(),
            direct_capture: None,
        };
        let text = report.format_paste_ready();
        assert!(text.contains("Kernel: Microsoft Windows [Version 10.0.22631.4460]\n"));
        assert!(text.contains("FFmpeg: bundled (avcodec-62.dll)\n"));
        assert!(!text.contains("FFmpeg encoders:"));
        assert!(!text.contains("PipeWire:"));
        assert!(!text.contains("Portals:"));
    }
}
