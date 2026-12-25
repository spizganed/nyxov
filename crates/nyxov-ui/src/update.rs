//! Update check and self-update.
//!
//! The check reads the latest GitHub release. It sends no data about the
//! user: the request has only the app name and version in the User-Agent.
//! A self-managed install (AppImage, tarball, Windows installer or zip) can
//! download the release, verify the Ed25519 signature of `SHA256SUMS` with
//! the key built into the app, verify the file against `SHA256SUMS` and
//! update itself. Every other install only gets a note on how to update.

use std::fs::{self, File};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::{t, tf};
use serde::{Deserialize, Serialize};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// The GitHub API root of the repository.
pub const API: &str = "https://api.github.com/repos/spizganed/nyxov";
/// The version of this build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Seconds between two automatic checks.
pub const CHECK_EVERY: u64 = 24 * 60 * 60;
/// The checksum file of a release.
pub const SUMS: &str = "SHA256SUMS";
/// The raw 64-byte Ed25519 signature of the exact `SHA256SUMS` bytes.
pub const SUMS_SIG: &str = "SHA256SUMS.sig";
/// The raw 32-byte Ed25519 public key that signs `SHA256SUMS`.
pub const UPDATE_KEY: &[u8; 32] = include_bytes!("update_key.bin");
/// The binaries of the tarball. The install replaces them as a set.
pub const BINARIES: [&str; 4] = ["nyxov-daemon", "nyxov-ui", "nyxov", "nyxov-kms"];
/// The folder of the tarball with the bundled FFmpeg libraries.
const BUNDLE_LIBS: &str = "lib";
/// The folder of the tarball with the licences, FFmpeg's among them.
const BUNDLE_LICENSES: &str = "licenses";
/// A file of the tarball that no package or build tree has next to the
/// binaries.
const TARBALL_MARK: &str = "nyxov-daemon.service";
/// The files that the Windows zip must have.
const WINDOWS_BINARIES: [&str; 3] = ["nyxov-daemon.exe", "nyxov-ui.exe", "nyxov.exe"];
/// Only the Windows zip has this file.
const PORTABLE_MARK: &str = "nyxov-portable.txt";
/// Set for the app that an update starts: "1" asks it to start the daemon.
pub const RESTART_ENV: &str = "NYXOV_START_DAEMON";
/// Inno Setup writes this uninstaller next to the installed binaries on Windows.
pub const WINDOWS_UNINSTALLER: &str = "unins000.exe";
/// No release file is bigger than this.
const MAX_DOWNLOAD: u64 = 1 << 30;

/// What the app does about updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    /// Download and install a new release.
    Auto,
    /// Check and tell.
    #[default]
    Notify,
    /// Never check by itself.
    Off,
}

impl UpdateMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Notify, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t("Auto"),
            Self::Notify => t("Notify"),
            Self::Off => t("Off"),
        }
    }
}

/// The AUR `PKGBUILD` sets `NYXOV_PACKAGE=aur` in `build()`.
fn from_aur() -> bool {
    option_env!("NYXOV_PACKAGE") == Some("aur")
}

/// How this copy of Nyxov was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// The `.AppImage` file.
    AppImage(PathBuf),
    Flatpak,
    /// The Microsoft Store package, which the Store updates.
    Store,
    /// A deb, rpm or distro package: root owns the files.
    Package,
    /// The release tarball, unpacked in a folder that the user owns.
    Tarball(PathBuf),
    /// Installed via the Windows Inno Setup installer (`unins000.exe` next to the exe).
    WindowsInstaller(PathBuf),
    /// The Windows zip, unpacked in a folder that the user owns.
    Portable(PathBuf),
    /// Anything else: a build tree, `cargo install`.
    Other,
}

/// The facts that decide the install kind.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// The `APPIMAGE` variable.
    pub appimage: Option<PathBuf>,
    /// `FLATPAK_ID` is set or `/.flatpak-info` exists.
    pub flatpak: bool,
    /// The process runs from a Microsoft Store package.
    pub store: bool,
    pub exe_dir: PathBuf,
    /// The user can write in the folder of the executable.
    pub dir_writable: bool,
    /// The unit file of the tarball is next to the executable.
    pub tarball_mark: bool,
    /// Inno Setup's `unins000.exe` is next to the executable (Windows).
    pub windows_uninstaller: bool,
    /// `PORTABLE_MARK` is next to the executable.
    pub portable_mark: bool,
}

/// True inside a Flatpak sandbox.
pub fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists()
}

/// The read-only mark of a Windows folder says nothing: Explorer sets it on
/// folders with an own icon, and Program Files has none. So try a file.
#[cfg(any(not(unix), test))]
fn can_write(dir: &Path) -> bool {
    let file = dir.join(format!(".nyxov-write-{}", std::process::id()));
    let made = fs::File::create(&file).is_ok();
    if made {
        let _ = fs::remove_file(&file);
    }
    made
}

impl Probe {
    pub fn here() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        #[cfg(unix)]
        let dir_writable = std::ffi::CString::new(exe_dir.as_os_str().as_encoded_bytes())
            // SAFETY: `access` reads the NUL-terminated path only.
            .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0);
        #[cfg(not(unix))]
        let dir_writable = !exe_dir.as_os_str().is_empty() && can_write(&exe_dir);
        #[cfg(windows)]
        let windows_uninstaller = exe_dir.join(WINDOWS_UNINSTALLER).is_file();
        #[cfg(not(windows))]
        let windows_uninstaller = false;
        Self {
            appimage: std::env::var_os("APPIMAGE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            flatpak: in_flatpak(),
            #[cfg(windows)]
            store: nyxov_core::store::folder().is_some(),
            #[cfg(not(windows))]
            store: false,
            tarball_mark: exe_dir.join(TARBALL_MARK).is_file(),
            portable_mark: exe_dir.join(PORTABLE_MARK).is_file(),
            windows_uninstaller,
            exe_dir,
            dir_writable,
        }
    }
}

impl InstallKind {
    pub fn detect(p: &Probe) -> Self {
        if let Some(path) = &p.appimage {
            return Self::AppImage(path.clone());
        }
        if p.flatpak {
            return Self::Flatpak;
        }
        if p.store {
            return Self::Store;
        }
        if p.windows_uninstaller {
            return Self::WindowsInstaller(p.exe_dir.clone());
        }
        if p.portable_mark && p.dir_writable {
            return Self::Portable(p.exe_dir.clone());
        }
        match (p.dir_writable, p.tarball_mark) {
            (true, true) => Self::Tarball(p.exe_dir.clone()),
            (true, false) => Self::Other,
            (false, _) => Self::Package,
        }
    }

    pub fn detect_here() -> Self {
        Self::detect(&Probe::here())
    }

    /// Flathub or the Microsoft Store updates the app, so it checks nothing
    /// by itself and shows no update settings.
    pub fn store_updates(&self) -> bool {
        matches!(self, Self::Flatpak | Self::Store)
    }

    /// True when the app can replace itself.
    pub fn can_self_update(&self) -> bool {
        matches!(
            self,
            Self::AppImage(_) | Self::Tarball(_) | Self::WindowsInstaller(_) | Self::Portable(_)
        )
    }

    /// What to tell the user when the app cannot replace itself.
    pub fn how_to_update(&self) -> Option<&'static str> {
        match self {
            Self::AppImage(_)
            | Self::Tarball(_)
            | Self::WindowsInstaller(_)
            | Self::Portable(_) => None,
            Self::Flatpak => Some(t("Update with Flathub or your software center.")),
            Self::Store => Some(t("Update in the Microsoft Store.")),
            Self::Package if from_aur() => Some(t("To update, use your AUR helper.")),
            // Our deb, rpm and PKGBUILD are not in a distro repository, so
            // the system updater never sees them.
            Self::Package | Self::Other => Some(t(
                "To update, install the new release the same way you installed this one. On Arch, run the install command again. The AppImage updates itself.",
            )),
        }
    }

    /// The terminal command that installs `release` over a system package
    /// (deb, rpm or PKGBUILD), which the app cannot replace itself.
    pub fn update_command(&self, release: &Release) -> Option<String> {
        if *self != Self::Package || from_aur() {
            return None;
        }
        // Read once: the update dialog and About call this on every render.
        static DISTRO: std::sync::OnceLock<Distro> = std::sync::OnceLock::new();
        let distro = *DISTRO.get_or_init(|| {
            distro(&std::fs::read_to_string("/etc/os-release").unwrap_or_default())
        });
        // The package of our pacman repository has its own FFmpeg there. The
        // one that `makepkg` builds uses the FFmpeg of Arch.
        if distro == Distro::Arch && Path::new("/usr/lib/nyxov").is_dir() {
            return Some("sudo pacman -Syu".into());
        }
        update_command(distro, release)
    }

    /// The program that starts the new UI after an update.
    pub fn restart_program(&self) -> Option<PathBuf> {
        match self {
            Self::AppImage(path) => Some(path.clone()),
            Self::Tarball(dir) => Some(dir.join("nyxov-ui")),
            Self::WindowsInstaller(dir) | Self::Portable(dir) => Some(dir.join("nyxov-ui.exe")),
            _ => None,
        }
    }

    /// The name of the release file that this install needs.
    fn asset_name(&self, version: &str) -> Option<String> {
        match self {
            Self::AppImage(_) => Some(format!("Nyxov-{version}-x86_64.AppImage")),
            Self::Tarball(_) => Some(format!("nyxov-{version}-x86_64-linux.tar.gz")),
            Self::WindowsInstaller(_) => Some(format!("Nyxov-{version}-windows-x64-setup.exe")),
            Self::Portable(_) => Some(format!("Nyxov-{version}-windows-x64-portable.zip")),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    Num(u64),
    Word(String),
}

/// A semantic version. Build metadata does not count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<Ident>,
}

impl Version {
    /// Parse `1.2.3`, `v1.2.3` and `1.2.3-rc.1`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches('v');
        if text.contains(['/', '\\', '\0']) || text.contains("..") {
            return None;
        }
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let mut nums = [0u64; 3];
        for n in &mut nums {
            *n = parts.next()?.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some("") => return None,
            Some(p) => p
                .split('.')
                .map(|id| match id.parse::<u64>() {
                    Ok(n) => Ident::Num(n),
                    Err(_) => Ident::Word(id.to_string()),
                })
                .collect(),
        };
        Some(Self { core: nums, pre })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Equal,
                // A release is newer than its prereleases.
                (true, false) => Greater,
                (false, true) => Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

/// The family of a Linux distribution, by its package format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distro {
    Arch,
    Debian,
    Fedora,
    Other,
}

/// The family in the text of `/etc/os-release` (`ID` and `ID_LIKE`).
pub fn distro(os_release: &str) -> Distro {
    let ids: Vec<&str> = os_release
        .lines()
        .filter_map(|l| l.strip_prefix("ID=").or_else(|| l.strip_prefix("ID_LIKE=")))
        .flat_map(|v| v.trim_matches('"').split_whitespace())
        .collect();
    let any = |names: &[&str]| ids.iter().any(|id| names.contains(id));
    if any(&["arch"]) {
        Distro::Arch
    } else if any(&["debian", "ubuntu"]) {
        Distro::Debian
    } else if any(&["fedora", "rhel"]) {
        Distro::Fedora
    } else {
        Distro::Other
    }
}

/// `s` as one POSIX shell word. The URL comes from the release JSON.
pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The command that installs the package of `release` for `distro`.
/// `None` when the release has no package for it.
pub fn update_command(distro: Distro, release: &Release) -> Option<String> {
    let url = |wanted: fn(&str) -> bool| {
        release
            .assets
            .iter()
            .find(|a| wanted(&a.name))
            .map(|a| sh_quote(&a.url))
    };
    match distro {
        Distro::Arch => url(|n| n == "nyxov.PKGBUILD").map(|u| {
            format!(
                "mkdir -p ~/nyxov-pkg && cd ~/nyxov-pkg && curl -fLo PKGBUILD {u} && makepkg -si"
            )
        }),
        // A private folder, not a predictable file in the shared /tmp.
        Distro::Debian => url(|n| n.ends_with("_amd64.deb")).map(|u| {
            format!(
                "mkdir -p ~/nyxov-pkg && cd ~/nyxov-pkg && curl -fLo nyxov.deb {u} && sudo apt install ./nyxov.deb"
            )
        }),
        Distro::Fedora => {
            url(|n| n.ends_with(".x86_64.rpm")).map(|u| format!("sudo dnf install {u}"))
        }
        Distro::Other => None,
    }
}

/// A published release that is newer than this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v`.
    pub version: String,
    /// The release notes, as the author wrote them.
    pub notes: String,
    /// The release page.
    pub page: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

/// The newest release that is newer than `current`. A prerelease counts
/// only when `current` is a prerelease too.
fn pick(raw: Vec<RawRelease>, current: &Version) -> Option<Release> {
    raw.into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((Version::parse(&r.tag_name)?, r)))
        .filter(|(v, r)| (!r.prerelease && !v.is_prerelease()) || current.is_prerelease())
        .filter(|(v, _)| v > current)
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| Release {
            version: r.tag_name.trim_start_matches('v').to_string(),
            notes: r.body.unwrap_or_default(),
            page: r.html_url,
            assets: r
                .assets
                .into_iter()
                .map(|a| Asset {
                    name: a.name,
                    url: a.browser_download_url,
                })
                .collect(),
        })
}

/// Release notes as plain text, cut to `max` characters.
pub fn plain_notes(body: &str, max: usize) -> String {
    let lines: Vec<String> = body
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches('#')
                .replace(['*', '`'], "")
                .trim()
                .to_string()
        })
        .collect();
    let text = lines.join("\n");
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{}...", cut.trim_end())
}

/// True when 24 h passed since the last check. A clock that went back
/// also counts as due.
pub fn due(last_check: u64, now: u64) -> bool {
    last_check > now || now - last_check >= CHECK_EVERY
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The three files of `release` that an install needs: the file, the sums
/// and their signature.
fn plan<'a>(
    kind: &InstallKind,
    release: &'a Release,
) -> Result<(&'a Asset, &'a Asset, &'a Asset), String> {
    let name = kind
        .asset_name(&release.version)
        .ok_or(t("This install cannot update itself."))?;
    let find = |wanted: &str| release.assets.iter().find(|a| a.name == wanted);
    let file = find(&name).ok_or_else(|| tf("The release has no file {0}.", &[&name]))?;
    let sums = find(SUMS).ok_or_else(|| tf("The release has no {0}. Not installing.", &[&SUMS]))?;
    let sig = find(SUMS_SIG)
        .ok_or_else(|| tf("The release has no {0}. Not installing.", &[&SUMS_SIG]))?;
    Ok((file, sums, sig))
}

/// Check that `sig` is the Ed25519 signature of `sums` by `key`.
fn verify_sums(sums: &[u8], sig: &[u8], key: &[u8]) -> Result<(), String> {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(sums, sig)
        .map_err(|_| {
            tf(
                "The signature of {0} is not valid. Not installing.",
                &[&SUMS],
            )
        })
}

/// The hash of `name` in the text of a `SHA256SUMS` file.
pub fn parse_sums(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

// ring has no post-quantum key exchange, which rustls flags as deprecated.
// The classic exchange is enough for the GitHub API.
#[allow(deprecated)]
fn agent() -> Agent {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = Agent::config_builder()
        .tls_config(tls)
        .user_agent(format!("nyxov/{VERSION}"))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(20 * 60)))
        .build();
    Agent::new_with_config(config)
}

fn call(url: &str, limit: u64) -> Result<impl Read, ureq::Error> {
    let resp = agent()
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()?;
    Ok(resp.into_body().into_with_config().limit(limit).reader())
}

fn unreachable(url: &str, e: ureq::Error) -> String {
    tf("Cannot reach {0}: {1}", &[&host(url), &e])
}

fn get(url: &str, limit: u64) -> Result<impl Read, String> {
    call(url, limit).map_err(|e| unreachable(url, e))
}

fn host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

/// Ask `api` for a release newer than `current`.
pub fn check(api: &str, current: &str) -> Result<Option<Release>, String> {
    let current = Version::parse(current).ok_or(t("This build has no valid version."))?;
    let (url, list) = if current.is_prerelease() {
        (format!("{api}/releases?per_page=10"), true)
    } else {
        (format!("{api}/releases/latest"), false)
    };
    let mut text = String::new();
    let mut body = match call(&url, 4 << 20) {
        Ok(body) => body,
        // GitHub answers 404 while no release is published.
        Err(ureq::Error::StatusCode(404)) => {
            log::info!("update check: no release published yet");
            return Ok(None);
        }
        Err(e) => return Err(unreachable(&url, e)),
    };
    body.read_to_string(&mut text)
        .map_err(|e| tf("Cannot read the release list: {0}", &[&e]))?;
    let bad = |e: serde_json::Error| tf("The release list is not valid: {0}", &[&e]);
    let raw: Vec<RawRelease> = if list {
        serde_json::from_str(&text).map_err(bad)?
    } else {
        vec![serde_json::from_str(&text).map_err(bad)?]
    };
    Ok(pick(raw, &current))
}

/// Download `url` into `dest` and return the SHA-256 of the bytes.
pub(crate) fn download(url: &str, dest: &Path) -> Result<String, String> {
    let mut body = get(url, MAX_DOWNLOAD)?;
    let io = |e: std::io::Error| tf("Cannot write {0}: {1}", &[&dest.display(), &e]);
    let mut file = File::create(dest).map_err(io)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = body
            .read(&mut buf)
            .map_err(|e| tf("The download stopped: {0}", &[&e]))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(io)?;
    }
    file.sync_all().map_err(io)?;
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|e| {
        tf(
            "Cannot set permissions on {0}: {1}. Try updating manually.",
            &[&path.display(), &e],
        )
    })
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Download `release`, verify it and replace this install. The new files
/// take effect at the next start. On any error the old install stays as it
/// was.
///
/// For `WindowsInstaller`, `Ok` means the daemon stopped and the installer
/// started. The installer closes this app and starts the new one.
/// `key` is the Ed25519 public key that signs `SHA256SUMS`: `UPDATE_KEY`.
pub fn install(kind: &InstallKind, release: &Release, key: &[u8]) -> Result<(), String> {
    let (file, sums, sig) = plan(kind, release)?;
    let mut bytes = Vec::new();
    get(&sums.url, 1 << 20)?
        .read_to_end(&mut bytes)
        .map_err(|e| tf("Cannot read {0}: {1}", &[&SUMS, &e]))?;
    let mut sig_bytes = Vec::new();
    get(&sig.url, 1024)?
        .read_to_end(&mut sig_bytes)
        .map_err(|e| tf("Cannot read {0}: {1}", &[&SUMS_SIG, &e]))?;
    // No hash in the sums counts before the signature is good.
    verify_sums(&bytes, &sig_bytes, key)?;
    let text =
        String::from_utf8(bytes).map_err(|_| tf("{0} is not text. Not installing.", &[&SUMS]))?;
    let expected = parse_sums(&text, &file.name).ok_or_else(|| {
        tf(
            "{0} has no valid entry for {1}. Not installing.",
            &[&SUMS, &file.name],
        )
    })?;
    let dir = match kind {
        InstallKind::AppImage(path) => path.parent().map(Path::to_path_buf),
        InstallKind::Tarball(dir) | InstallKind::Portable(dir) => Some(dir.clone()),
        InstallKind::WindowsInstaller(_) => Some(std::env::temp_dir()),
        _ => None,
    }
    .ok_or(t("This install cannot update itself."))?;
    remove_old_stages(&dir);
    let stage = create_stage_dir(&dir)?;
    let result = stage_and_swap(kind, file, &expected, &dir, &stage);
    // Keep the staging dir when launching the Windows installer detached so we
    // do not race its startup; clean up on error or for in-place swaps.
    if result.is_err() || !matches!(kind, InstallKind::WindowsInstaller(_)) {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

/// Drop the staging dirs that earlier updates left: a full installer, or the
/// old files of a Windows zip, which cannot go while they run. The old window
/// can still be closing, so try for some seconds. Blocks.
pub fn remove_old_stages(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    // The list is fixed here: a new update makes its own dir meanwhile.
    let mut old: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".nyxov-update-")
        })
        .map(|e| e.path())
        .collect();
    for tries_left in (0..10).rev() {
        old.retain(|p| match fs::remove_dir_all(p) {
            Ok(()) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                if tries_left == 0 {
                    log::warn!("update: cannot remove {}: {e}", p.display());
                }
                true
            }
        });
        if old.is_empty() || tries_left == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn create_stage_dir(dir: &Path) -> Result<PathBuf, String> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stage = dir.join(format!(".nyxov-update-{pid}-{seq}"));
        match fs::create_dir(&stage) {
            Ok(()) => return Ok(stage),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(tf("Cannot write in {0}: {1}", &[&dir.display(), &e])),
        }
    }
    Err(tf(
        "Cannot create temporary update folder in {0}. Check disk space and permissions.",
        &[&dir.display()],
    ))
}

fn is_single_component(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn stage_and_swap(
    kind: &InstallKind,
    file: &Asset,
    expected: &str,
    dir: &Path,
    stage: &Path,
) -> Result<(), String> {
    if !is_single_component(&file.name) {
        return Err(tf("Invalid asset name: {0}", &[&file.name]));
    }
    let part = stage.join(&file.name);
    let got = download(&file.url, &part)?;
    if got != expected {
        return Err(tf(
            "The download of {0} does not match {1}. Not installing. Try again later.",
            &[&file.name, &SUMS],
        ));
    }
    match kind {
        InstallKind::AppImage(target) => {
            make_executable(&part)?;
            fs::rename(&part, target)
                .map_err(|e| tf("Cannot replace {0}: {1}", &[&target.display(), &e]))?;
        }
        InstallKind::Tarball(_) | InstallKind::Portable(_) => {
            let out = stage.join("new");
            fs::create_dir(&out).map_err(|e| tf("Cannot unpack: {0}", &[&e]))?;
            let zip = matches!(kind, InstallKind::Portable(_));
            let mut tar = Command::new(tar_program());
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut tar, CREATE_NO_WINDOW);
            tar.arg("-xf").arg(&part).arg("-C").arg(&out);
            if !zip {
                tar.arg("--no-same-owner");
            }
            let status = tar.status().map_err(|e| tf("Cannot run tar: {0}", &[&e]))?;
            if !status.success() {
                return Err(t("The update file is damaged. Try downloading again.").into());
            }
            let binaries: &[&str] = if zip { &WINDOWS_BINARIES } else { &BINARIES };
            for name in binaries {
                let path = out.join(name);
                let is_file = fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
                if !is_file {
                    return Err(tf("The archive has no {0}. Not installing.", &[&name]));
                }
                make_executable(&path)?;
                // Windows syncs only a file that is open for writing.
                File::options()
                    .read(true)
                    .write(cfg!(windows))
                    .open(&path)
                    .and_then(|f| f.sync_all())
                    .map_err(|e| tf("Cannot write {0}: {1}", &[&name, &e]))?;
            }
            // Back up existing binaries first and roll back on any failure so
            // a partial rename never leaves mixed versions on disk.
            // Windows can rename a program that runs, but not delete it.
            let names = if zip {
                all_names(&out)?
            } else {
                tarball_names(&out)
            };
            swap_with(&names, &out, dir, stage, |src, dst| fs::rename(src, dst))?;
        }
        InstallKind::WindowsInstaller(_) => {
            // The installer kills a running daemon. Stop it first, so it ends
            // its saves.
            stop_daemon()?;
            launch_windows_installer(&part)?;
            return Ok(());
        }
        _ => return Err(t("This install cannot update itself.").into()),
    }
    sync_dir(dir);
    Ok(())
}

/// Ask a running daemon to stop and wait until it is gone.
fn stop_daemon() -> Result<(), String> {
    use nyxov_core::ipc;
    ipc::stop_and_wait(&ipc::socket_path(), ipc::STOP_WAIT).map_err(|e| {
        log::error!("update: {e}");
        t("The recorder did not stop. Quit Nyxov and try updating again.").into()
    })
}

fn launch_windows_installer(installer: &Path) -> Result<(), String> {
    let mut cmd = Command::new(installer);
    cmd.args([
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/RELAUNCH=1",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
        .map_err(|e| tf("Cannot launch {0}: {1}", &[&installer.display(), &e]))?;
    Ok(())
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows has a `tar` that also reads zip files. A full path: another `tar`
/// can come first in `PATH`.
fn tar_program() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => Path::new(&root).join("System32").join("tar.exe"),
        _ => "tar".into(),
    }
}

/// What the tarball in `out` replaces. Since 0.2.0 the binaries load the
/// bundled FFmpeg from `lib/` next to them (RUNPATH), and `licenses/` holds
/// its GPL licences: both belong to the set. Older archives have neither.
fn tarball_names(out: &Path) -> Vec<String> {
    let dirs = [BUNDLE_LIBS, BUNDLE_LICENSES]
        .into_iter()
        .filter(|d| out.join(d).is_dir());
    BINARIES
        .into_iter()
        .chain(dirs)
        .map(str::to_string)
        .collect()
}

/// The files and folders in `out`.
fn all_names(out: &Path) -> Result<Vec<String>, String> {
    fs::read_dir(out)
        .and_then(|entries| {
            entries
                .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
                .collect()
        })
        .map_err(|e| tf("Cannot unpack: {0}", &[&e]))
}

/// Move `names` from `out` to `dir`, all or nothing. The old ones go to
/// `old` in `stage`.
fn swap_with<F>(
    names: &[String],
    out: &Path,
    dir: &Path,
    stage: &Path,
    mut rename: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let remove = |path: &Path| {
        let _ = if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
    };
    let backup = stage.join("old");
    fs::create_dir(&backup).map_err(|e| tf("Cannot prepare backup: {0}", &[&e]))?;
    let mut backed_up = Vec::new();
    for name in names {
        let dst = dir.join(name);
        match fs::rename(&dst, backup.join(name)) {
            Ok(()) => backed_up.push(name),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                for prev in backed_up.into_iter().rev() {
                    let _ = fs::rename(backup.join(prev), dir.join(prev));
                }
                return Err(tf("Cannot replace {0}: {1}", &[&name, &e]));
            }
        }
    }
    let mut installed = Vec::new();
    for name in names {
        if let Err(e) = rename(&out.join(name), &dir.join(name)) {
            for prev in installed.into_iter().rev() {
                remove(&dir.join(prev));
            }
            for prev in backed_up.into_iter().rev() {
                let _ = fs::rename(backup.join(prev), dir.join(prev));
            }
            return Err(tf("Cannot replace {0}: {1}", &[&name, &e]));
        }
        installed.push(name);
    }
    Ok(())
}

/// What the app knows about updates. The views read it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(Release),
    /// The new version is on disk. The user restarts to use it.
    Ready(String),
    Failed(String),
}

#[cfg(test)]
mod tests {
    #[test]
    fn distro_comes_from_id_and_id_like() {
        assert_eq!(distro("ID=cachyos\nID_LIKE=arch\n"), Distro::Arch);
        assert_eq!(distro("ID=ubuntu\nID_LIKE=debian\n"), Distro::Debian);
        assert_eq!(
            distro("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n"),
            Distro::Debian
        );
        assert_eq!(distro("ID=fedora\n"), Distro::Fedora);
        assert_eq!(distro("ID=nixos\n"), Distro::Other);
    }

    #[test]
    fn update_command_uses_the_package_of_the_release() {
        let asset = |name: &str| Asset {
            name: name.into(),
            url: format!("https://x/{name}"),
        };
        let r = Release {
            version: "0.2.0".into(),
            notes: String::new(),
            page: String::new(),
            assets: vec![
                asset("nyxov_0.2.0_amd64.deb"),
                asset("nyxov-0.2.0-1.x86_64.rpm"),
                asset("nyxov.PKGBUILD"),
            ],
        };
        assert_eq!(
            update_command(Distro::Fedora, &r).unwrap(),
            "sudo dnf install 'https://x/nyxov-0.2.0-1.x86_64.rpm'"
        );
        assert!(
            update_command(Distro::Debian, &r)
                .unwrap()
                .contains("apt install ./nyxov.deb")
        );
        assert!(
            update_command(Distro::Arch, &r)
                .unwrap()
                .contains("curl -fLo PKGBUILD 'https://x/nyxov.PKGBUILD'")
        );
        assert_eq!(update_command(Distro::Other, &r), None);
    }

    #[test]
    fn update_command_quotes_the_url() {
        assert_eq!(
            sh_quote("https://x/a b;$(c)'d"),
            "'https://x/a b;$(c)'\\''d'"
        );
    }

    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn probe() -> Probe {
        Probe {
            exe_dir: "/opt/nyxov".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_folder_with_the_read_only_mark_of_explorer_is_writable() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        {
            let mut p = fs::metadata(dir.path()).unwrap().permissions();
            p.set_readonly(true);
            fs::set_permissions(dir.path(), p).unwrap();
        }
        assert!(can_write(dir.path()));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(!can_write(&dir.path().join("missing")));
    }

    #[test]
    fn install_kind_is_detected() {
        let appimage = Probe {
            appimage: Some("/home/u/Nyxov.AppImage".into()),
            dir_writable: false,
            ..probe()
        };
        assert_eq!(
            InstallKind::detect(&appimage),
            InstallKind::AppImage("/home/u/Nyxov.AppImage".into())
        );
        let flatpak = Probe {
            flatpak: true,
            dir_writable: true,
            ..probe()
        };
        assert_eq!(InstallKind::detect(&flatpak), InstallKind::Flatpak);
        let store = Probe {
            store: true,
            ..probe()
        };
        assert_eq!(InstallKind::detect(&store), InstallKind::Store);
        // A package: the user cannot write in the folder.
        assert_eq!(InstallKind::detect(&probe()), InstallKind::Package);
        let tarball = Probe {
            dir_writable: true,
            tarball_mark: true,
            ..probe()
        };
        let kind = InstallKind::detect(&tarball);
        assert_eq!(kind, InstallKind::Tarball("/opt/nyxov".into()));
        assert!(kind.can_self_update() && kind.how_to_update().is_none());
        // Windows Inno Setup install: unins000.exe next to the exe, even if dir is read-only.
        let win = Probe {
            exe_dir: r"C:\Program Files\Nyxov".into(),
            dir_writable: false,
            windows_uninstaller: true,
            ..probe()
        };
        let kind = InstallKind::detect(&win);
        assert_eq!(
            kind,
            InstallKind::WindowsInstaller(r"C:\Program Files\Nyxov".into())
        );
        assert!(kind.can_self_update() && kind.how_to_update().is_none());
        assert_eq!(
            kind.restart_program(),
            Some(PathBuf::from(r"C:\Program Files\Nyxov").join("nyxov-ui.exe"))
        );
        // The Windows zip. The uninstaller of an install wins.
        let zip = Probe {
            dir_writable: true,
            portable_mark: true,
            ..probe()
        };
        let kind = InstallKind::detect(&zip);
        assert_eq!(kind, InstallKind::Portable("/opt/nyxov".into()));
        assert!(kind.can_self_update() && kind.how_to_update().is_none());
        assert_eq!(
            kind.restart_program(),
            Some(PathBuf::from("/opt/nyxov").join("nyxov-ui.exe"))
        );
        let both = Probe {
            windows_uninstaller: true,
            ..zip
        };
        assert!(matches!(
            InstallKind::detect(&both),
            InstallKind::WindowsInstaller(_)
        ));
        // A build tree is writable but not a tarball.
        let build = Probe {
            dir_writable: true,
            ..probe()
        };
        assert_eq!(InstallKind::detect(&build), InstallKind::Other);
        for kind in [
            InstallKind::Flatpak,
            InstallKind::Store,
            InstallKind::Package,
            InstallKind::Other,
        ] {
            assert!(!kind.can_self_update());
            assert!(kind.how_to_update().is_some());
        }
        assert!(
            InstallKind::Flatpak
                .how_to_update()
                .unwrap()
                .contains("Flathub")
        );
        assert!(
            InstallKind::Package
                .how_to_update()
                .unwrap()
                .contains("run the install command again")
        );
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions_compare_like_semver() {
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("v1.0.0") > v("0.99.99"));
        assert!(v("0.10.0") > v("0.9.0"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("0.1.0-rc.1") < v("0.1.0"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-rc.1") > v("1.0.0-rc"));
        assert!(v("1.0.0-rc.1") > v("1.0.0-beta.9"));
        assert_eq!(v("1.0.0+build5"), v("1.0.0"));
        assert!(Version::parse("1.0").is_none());
        assert!(Version::parse("nightly").is_none());
        assert!(Version::parse("1.0.0-").is_none());
    }

    fn raw(tag: &str, prerelease: bool, draft: bool) -> RawRelease {
        RawRelease {
            tag_name: tag.into(),
            draft,
            prerelease,
            body: Some("## New\n- **fast** thing".into()),
            html_url: format!("https://example.test/{tag}"),
            assets: Vec::new(),
        }
    }

    #[test]
    fn newest_release_wins_and_prereleases_need_a_prerelease_build() {
        let list = || {
            vec![
                raw("v0.3.0-rc.1", true, false),
                raw("v0.2.0", false, false),
                raw("v0.9.0", false, true),
                raw("junk", false, false),
            ]
        };
        let stable = pick(list(), &v("0.1.0")).unwrap();
        assert_eq!(stable.version, "0.2.0");
        assert!(pick(list(), &v("0.2.0")).is_none(), "same version");
        assert!(pick(list(), &v("0.3.0")).is_none());
        // A release candidate build updates to its final release.
        let fin = pick(vec![raw("v0.3.0", false, false)], &v("0.3.0-rc.1")).unwrap();
        assert_eq!(fin.version, "0.3.0");
        let pre = pick(list(), &v("0.2.0-rc.1")).unwrap();
        assert_eq!(pre.version, "0.3.0-rc.1");
    }

    #[test]
    fn notes_become_short_plain_text() {
        assert_eq!(plain_notes("## New\n- **fast** `x`", 100), "New\n- fast x");
        let long = "a".repeat(50);
        let cut = plain_notes(&long, 10);
        assert_eq!(cut, format!("{}...", "a".repeat(10)));
    }

    #[test]
    fn checks_are_due_after_24_hours() {
        assert!(due(0, 100_000));
        assert!(!due(1000, 1000 + CHECK_EVERY - 1));
        assert!(due(1000, 1000 + CHECK_EVERY));
        assert!(due(5000, 10), "the clock went back");
    }

    fn release(version: &str, names: &[&str]) -> Release {
        Release {
            version: version.into(),
            notes: String::new(),
            page: String::new(),
            assets: names
                .iter()
                .map(|n| Asset {
                    name: (*n).into(),
                    url: format!("http://x/{n}"),
                })
                .collect(),
        }
    }

    #[test]
    fn the_right_asset_and_the_sums_are_chosen() {
        let r = release(
            "0.2.0",
            &[
                "Nyxov-0.2.0-x86_64.AppImage",
                "nyxov-0.2.0-x86_64-linux.tar.gz",
                "Nyxov-0.2.0-windows-x64-setup.exe",
                "nyxov_0.2.0_amd64.deb",
                SUMS,
                SUMS_SIG,
            ],
        );
        let appimage = InstallKind::AppImage("/x".into());
        assert_eq!(
            plan(&appimage, &r).unwrap().0.name,
            "Nyxov-0.2.0-x86_64.AppImage"
        );
        let tarball = InstallKind::Tarball("/x".into());
        assert_eq!(
            plan(&tarball, &r).unwrap().0.name,
            "nyxov-0.2.0-x86_64-linux.tar.gz"
        );
        let win = InstallKind::WindowsInstaller("/x".into());
        let (win_file, win_sums, win_sig) = plan(&win, &r).unwrap();
        assert_eq!(win_file.name, "Nyxov-0.2.0-windows-x64-setup.exe");
        assert_eq!(win_sums.name, SUMS);
        assert_eq!(win_sig.name, SUMS_SIG);
        let mut no_sig = r.clone();
        no_sig.assets.retain(|a| a.name != SUMS_SIG);
        assert!(plan(&appimage, &no_sig).unwrap_err().contains(SUMS_SIG));
        let no_sums = release("0.2.0", &["Nyxov-0.2.0-x86_64.AppImage"]);
        assert!(plan(&appimage, &no_sums).unwrap_err().contains(SUMS));
        let no_win_sums = release("0.2.0", &["Nyxov-0.2.0-windows-x64-setup.exe"]);
        assert!(plan(&win, &no_win_sums).unwrap_err().contains(SUMS));
        let no_file = release("0.2.0", &[SUMS, SUMS_SIG]);
        assert!(plan(&appimage, &no_file).is_err());
        assert!(plan(&win, &no_file).is_err());
        assert!(plan(&InstallKind::Package, &r).is_err());
    }

    #[test]
    fn sums_parse_in_the_sha256sum_format() {
        let h1 = "a".repeat(64);
        let h2 = "B".repeat(64);
        let text = format!("{h1}  one.tar.gz\n{h2} *two.AppImage\nshort  three\n");
        assert_eq!(parse_sums(&text, "one.tar.gz"), Some(h1));
        assert_eq!(parse_sums(&text, "two.AppImage"), Some(h2.to_lowercase()));
        assert_eq!(parse_sums(&text, "three"), None);
        assert_eq!(parse_sums(&text, "four"), None);
    }

    /// A fake host on 127.0.0.1. It answers GET with the body of the route
    /// or 404. It runs until the test process ends.
    fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut line = String::new();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let mut header = String::new();
                while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
                    header.clear();
                }
                let body = routes.iter().find(|(p, _)| *p == path).map(|(_, b)| b);
                let (status, body) = match body {
                    Some(b) => ("200 OK", b.as_slice()),
                    None => ("404 Not Found", &b""[..]),
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(body);
            }
        });
        base
    }

    fn sha(bytes: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn latest_json(base: &str, tag: &str) -> String {
        let v = tag.trim_start_matches('v');
        format!(
            r#"{{"tag_name":"{tag}","prerelease":false,"draft":false,"body":"notes","html_url":"{base}/page",
"assets":[
{{"name":"Nyxov-{v}-x86_64.AppImage","browser_download_url":"{base}/app"}},
{{"name":"nyxov-{v}-x86_64-linux.tar.gz","browser_download_url":"{base}/tar"}},
{{"name":"SHA256SUMS","browser_download_url":"{base}/sums"}}]}}"#
        )
    }

    #[test]
    fn check_finds_a_newer_release_and_nothing_for_the_same_one() {
        let routes_for = |tag: &str| {
            // The base is not known before `serve`, so the JSON uses a
            // fixed port placeholder that no test downloads from.
            vec![(
                "/releases/latest",
                latest_json("http://127.0.0.1:1", tag).into_bytes(),
            )]
        };
        let base = serve(routes_for("v0.2.0"));
        let r = check(&base, "0.1.0").unwrap().unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.notes, "notes");
        assert_eq!(r.assets.len(), 3);
        assert!(check(&base, "0.2.0").unwrap().is_none());
        // A 404 means no release is published yet; a dead host is an error.
        assert!(check(&format!("{base}/nope"), "0.1.0").unwrap().is_none());
        assert!(check("http://127.0.0.1:1", "0.1.0").is_err());
    }

    /// The test signing key. Its public half replaces `UPDATE_KEY`.
    fn test_key() -> ring::signature::Ed25519KeyPair {
        ring::signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap()
    }

    fn test_public() -> Vec<u8> {
        use ring::signature::KeyPair;
        test_key().public_key().as_ref().to_vec()
    }

    fn install(kind: &InstallKind, release: &Release) -> Result<(), String> {
        super::install(kind, release, &test_public())
    }

    /// A release served by a fake host, with the files of a tarball and an
    /// AppImage, the sums that `sums_for` builds and their signature.
    fn fake_release(
        tar: Vec<u8>,
        app: Vec<u8>,
        sums_for: impl Fn(&[u8], &[u8]) -> String,
    ) -> Release {
        let sums = sums_for(&tar, &app).into_bytes();
        let sig = test_key().sign(&sums).as_ref().to_vec();
        fake_release_signed(tar, app, sums, sig)
    }

    fn fake_release_signed(tar: Vec<u8>, app: Vec<u8>, sums: Vec<u8>, sig: Vec<u8>) -> Release {
        let base = serve(vec![
            ("/tar", tar),
            ("/app", app),
            ("/sums", sums),
            ("/sig", sig),
        ]);
        release(
            "0.2.0",
            &[
                "Nyxov-0.2.0-x86_64.AppImage",
                "nyxov-0.2.0-x86_64-linux.tar.gz",
                SUMS,
                SUMS_SIG,
            ],
        )
        .with_base(&base)
    }

    impl Release {
        fn with_base(mut self, base: &str) -> Self {
            for a in &mut self.assets {
                let path = match a.name.as_str() {
                    SUMS => "sums",
                    SUMS_SIG => "sig",
                    n if n.ends_with(".AppImage") => "app",
                    _ => "tar",
                };
                a.url = format!("{base}/{path}");
            }
            self
        }
    }

    fn good_sums(tar: &[u8], app: &[u8]) -> String {
        format!(
            "{}  nyxov-0.2.0-x86_64-linux.tar.gz\n{}  Nyxov-0.2.0-x86_64.AppImage\n",
            sha(tar),
            sha(app)
        )
    }

    /// A tarball with the three binaries, each holding `tag`.
    fn tarball(tag: &str, with: &[&str]) -> Vec<u8> {
        let src = tempfile::tempdir().unwrap();
        for name in with {
            fs::write(src.path().join(name), format!("{name} {tag}")).unwrap();
        }
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("t.tar.gz");
        let mut cmd = Command::new("tar");
        cmd.arg("-czf")
            .arg(&file)
            .arg("-C")
            .arg(src.path())
            .arg(".");
        assert!(cmd.status().unwrap().success());
        fs::read(file).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn tarball_install_replaces_the_binaries_together() {
        let dir = tempfile::tempdir().unwrap();
        for name in BINARIES {
            fs::write(dir.path().join(name), "old").unwrap();
        }
        let r = fake_release(tarball("new", &BINARIES), b"app".to_vec(), good_sums);
        install(&InstallKind::Tarball(dir.path().into()), &r).unwrap();
        for name in BINARIES {
            let path = dir.path().join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("{name} new"));
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }
        assert!(!dir.path().join(".nyxov-update").exists());
    }

    #[test]
    fn tarball_with_a_missing_binary_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for name in BINARIES {
            fs::write(dir.path().join(name), "old").unwrap();
        }
        let r = fake_release(
            tarball("new", &["nyxov", "nyxov-ui"]),
            b"app".to_vec(),
            good_sums,
        );
        let err = install(&InstallKind::Tarball(dir.path().into()), &r).unwrap_err();
        assert!(err.contains("nyxov-daemon"), "{err}");
        for name in BINARIES {
            assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), "old");
        }
    }

    #[test]
    fn appimage_install_replaces_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Nyxov.AppImage");
        fs::write(&target, "old").unwrap();
        let r = fake_release(tarball("x", &BINARIES), b"new image".to_vec(), good_sums);
        install(&InstallKind::AppImage(target.clone()), &r).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new image");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o111,
            0o111
        );
    }

    #[test]
    fn a_hash_mismatch_or_missing_sums_refuses_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Nyxov.AppImage");
        fs::write(&target, "old").unwrap();
        let kind = InstallKind::AppImage(target.clone());
        // The sums name another content.
        let r = fake_release(vec![], b"new image".to_vec(), |t, _| good_sums(t, b"other"));
        let err = install(&kind, &r).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        // The sums have no line for the file.
        let r = fake_release(vec![], b"new image".to_vec(), |_, _| "\n".into());
        let err = install(&kind, &r).unwrap_err();
        assert!(err.contains("Not installing"), "{err}");
        // The release has no sums file.
        let mut r = fake_release(vec![], b"new image".to_vec(), good_sums);
        r.assets.retain(|a| a.name != SUMS);
        assert!(install(&kind, &r).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert!(!dir.path().join(".nyxov-update").exists());
    }

    #[test]
    fn a_bad_or_missing_signature_refuses_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Nyxov.AppImage");
        fs::write(&target, "old").unwrap();
        let kind = InstallKind::AppImage(target.clone());
        let app = b"evil image".to_vec();
        let sums = good_sums(&[], &app).into_bytes();
        // Signed by another key.
        let other = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
        let sig = other.sign(&sums).as_ref().to_vec();
        let r = fake_release_signed(vec![], app.clone(), sums.clone(), sig);
        let err = install(&kind, &r).unwrap_err();
        assert!(err.contains("signature"), "{err}");
        // A good signature over other bytes.
        let sig = test_key().sign(b"other").as_ref().to_vec();
        let r = fake_release_signed(vec![], app.clone(), sums.clone(), sig);
        assert!(install(&kind, &r).unwrap_err().contains("signature"));
        // An empty signature file.
        let r = fake_release_signed(vec![], app.clone(), sums.clone(), Vec::new());
        assert!(install(&kind, &r).unwrap_err().contains("signature"));
        // No signature file in the release.
        let mut r = fake_release(vec![], app, good_sums);
        r.assets.retain(|a| a.name != SUMS_SIG);
        assert!(install(&kind, &r).unwrap_err().contains(SUMS_SIG));
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    }

    /// The whole update of the zip version, while its programs run.
    #[cfg(windows)]
    #[test]
    fn a_zip_install_replaces_programs_that_run() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        fs::create_dir(&app).unwrap();
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/ping.exe");
        for name in WINDOWS_BINARIES {
            fs::copy(&ping, app.join(name)).unwrap();
        }
        fs::write(app.join("mine.txt"), "keep").unwrap();
        let mut running = Command::new(app.join("nyxov-daemon.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let new = dir.path().join("new");
        fs::create_dir_all(new.join("licenses")).unwrap();
        for name in WINDOWS_BINARIES
            .into_iter()
            .chain(["licenses/a.txt", "avcodec-63.dll"])
        {
            fs::write(new.join(name), "new").unwrap();
        }
        let zip = dir.path().join("t.zip");
        let made = Command::new(tar_program())
            .arg("-a")
            .arg("-cf")
            .arg(&zip)
            .arg("-C")
            .arg(&new)
            .arg(".")
            .status()
            .unwrap();
        assert!(made.success());
        let zip = fs::read(zip).unwrap();
        const NAME: &str = "Nyxov-0.2.0-windows-x64-portable.zip";
        let sums = format!("{}  {NAME}\n", sha(&zip)).into_bytes();
        let sig = test_key().sign(&sums).as_ref().to_vec();
        let base = serve(vec![("/tar", zip), ("/sums", sums), ("/sig", sig)]);
        let r = release("0.2.0", &[NAME, SUMS, SUMS_SIG]).with_base(&base);

        let done = install(&InstallKind::Portable(app.clone()), &r);
        let alive = running.try_wait().unwrap().is_none();
        let _ = running.kill();
        let _ = running.wait();
        done.unwrap();
        assert!(alive);
        for name in WINDOWS_BINARIES
            .into_iter()
            .chain(["licenses/a.txt", "avcodec-63.dll"])
        {
            assert_eq!(fs::read_to_string(app.join(name)).unwrap(), "new", "{name}");
        }
        assert_eq!(fs::read_to_string(app.join("mine.txt")).unwrap(), "keep");
        // The program that ran is still in the staging folder until now.
        remove_old_stages(&app);
        assert_eq!(all_names(&app).unwrap().len(), 6);
    }

    #[test]
    fn create_stage_dir_is_unique() {
        let dir = tempfile::tempdir().unwrap();
        let first = create_stage_dir(dir.path()).unwrap();
        let second = create_stage_dir(dir.path()).unwrap();
        assert_ne!(first, second);
        assert!(first.is_dir());
        assert!(second.is_dir());
    }

    #[test]
    fn tarball_swap_rolls_back_on_rename_failure() {
        let dir = tempfile::tempdir().unwrap();
        let stage = create_stage_dir(dir.path()).unwrap();
        let out = stage.join("new");
        fs::create_dir(&out).unwrap();
        for name in BINARIES {
            fs::write(dir.path().join(name), format!("{name} old")).unwrap();
            fs::write(out.join(name), format!("{name} new")).unwrap();
        }
        let err = swap_with(
            &tarball_names(&out),
            &out,
            dir.path(),
            &stage,
            |src, dst| {
                if dst.file_name().and_then(|s| s.to_str()) == Some("nyxov-ui") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "blocked",
                    ));
                }
                fs::rename(src, dst)
            },
        )
        .unwrap_err();
        assert!(err.contains("nyxov-ui"), "{err}");
        for name in BINARIES {
            assert_eq!(
                fs::read_to_string(dir.path().join(name)).unwrap(),
                format!("{name} old")
            );
        }
    }

    #[test]
    fn tarball_swap_takes_the_bundled_libs_and_rolls_them_back() {
        let lib = |root: &Path| root.join(BUNDLE_LIBS).join("libavcodec-nyxov.so.63");
        for fail in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let stage = create_stage_dir(dir.path()).unwrap();
            let out = stage.join("new");
            fs::create_dir_all(out.join(BUNDLE_LIBS)).unwrap();
            fs::create_dir(dir.path().join(BUNDLE_LIBS)).unwrap();
            fs::write(lib(dir.path()), "old").unwrap();
            fs::write(lib(&out), "new").unwrap();
            for name in BINARIES {
                fs::write(dir.path().join(name), "old").unwrap();
                fs::write(out.join(name), "new").unwrap();
            }
            let r = swap_with(
                &tarball_names(&out),
                &out,
                dir.path(),
                &stage,
                |src, dst| {
                    if fail && dst.ends_with(BUNDLE_LIBS) {
                        return Err(std::io::Error::other("blocked"));
                    }
                    fs::rename(src, dst)
                },
            );
            assert_eq!(r.is_err(), fail);
            let want = if fail { "old" } else { "new" };
            assert_eq!(fs::read_to_string(lib(dir.path())).unwrap(), want);
            for name in BINARIES {
                assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), want);
            }
        }
    }

    #[test]
    fn version_parse_and_asset_reject_path_traversal() {
        assert!(Version::parse("v1.0.0+../../evil").is_none());
        assert!(Version::parse("v1.0.0-a/../../evil").is_none());
        assert!(Version::parse(r"v1.0.0-a\evil").is_none());
        assert!(!is_single_component("../evil"));
        assert!(!is_single_component("sub/evil"));
        assert!(is_single_component("Nyxov-1.0.0-x86_64.AppImage"));
    }
}
