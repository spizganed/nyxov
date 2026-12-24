//! GPU prober: PCI IDs from `/sys/class/drm`, and the profile pick.
//!
//! The prober reads `card*/device/vendor` and `card*/device/device`.
//! The live encoder probe lives in `nyxov-encode` (it opens real encoders
//! through FFmpeg). Its result, [`EncoderCaps`], comes in here as plain data.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::profile::{GpuProfile, ProfileSet, Recommended, Vendor};

/// One GPU from sysfs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciGpu {
    pub vendor_id: u16,
    pub device_id: u16,
    /// Dedicated VRAM in bytes, from `device/mem_info_vram_total`. Only the
    /// `amdgpu` driver writes this file; it is `None` for other drivers.
    pub vram_bytes: Option<u64>,
}

impl PciGpu {
    /// The vendor, if Nyxov knows it.
    pub fn vendor(&self) -> Option<Vendor> {
        vendor_from_pci(self.vendor_id)
    }

    /// `vendor:device` in lower case hex, the format of `pci_id_overrides`.
    pub fn pci_id(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.device_id)
    }

    /// A discrete GPU: NVIDIA, an Intel Arc card, or more than 2 GiB of
    /// dedicated VRAM. An AMD APU or an Intel iGPU reports less or none.
    pub fn is_discrete(&self) -> bool {
        let arc = self.vendor() == Some(Vendor::Intel)
            && matches!(self.device_id, 0x4905..=0x4909 | 0x5690..=0x56c1 | 0xe202..=0xe2ff);
        self.vendor() == Some(Vendor::Nvidia) || arc || self.vram_bytes.unwrap_or(0) > 2 << 30
    }

    /// False for the known GPUs without a video encoder.
    pub fn has_encoder(&self) -> bool {
        !NO_ENCODER.contains(&(self.vendor_id, self.device_id))
    }
}

/// GPUs without a video encoder (AMF hardware table, NVIDIA support
/// matrix; IDs from pci.ids). Other parts without one (Oland, other GM108
/// laptop chips, GK107 GT 1030) fail the live probe, and
/// `nyxov_encode::select_gpu` then moves on to the next GPU.
const NO_ENCODER: &[(u16, u16)] = &[
    // Navi 24: RX 6300, 6400, 6500 XT, 6500M, PRO W6300, W6400, W6500M.
    (0x1002, 0x7421),
    (0x1002, 0x7422),
    (0x1002, 0x7423),
    (0x1002, 0x7424),
    (0x1002, 0x743f),
    // GM108M: MX130, MX110.
    (0x10de, 0x174d),
    (0x10de, 0x174e),
    // GP107M with NVENC fused off: MX350.
    (0x10de, 0x1c94),
    (0x10de, 0x1c96),
    // GP108: GT 1030; GP108M: MX150, MX230, MX250, MX330.
    (0x10de, 0x1d01),
    (0x10de, 0x1d10),
    (0x10de, 0x1d11),
    (0x10de, 0x1d12),
    (0x10de, 0x1d13),
    (0x10de, 0x1d16),
    (0x10de, 0x1d52),
    (0x10de, 0x1d56),
    // TU117M with NVENC disabled: MX450.
    (0x10de, 0x1f97),
    (0x10de, 0x1f98),
    (0x10de, 0x1f9c),
    // GA107M: MX570 A.
    (0x10de, 0x25aa),
];

/// The config `gpu` key: which GPU encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuChoice {
    /// [`pick_gpu`] ranks the GPUs.
    #[default]
    Auto,
    /// The integrated GPU, for example to keep the discrete GPU free.
    Igpu,
    /// One GPU by PCI ID, `vendor:device` in hex.
    Pci(u16, u16),
}

impl GpuChoice {
    /// Parse the config value. A missing value is `Auto`; an unknown value
    /// is `Auto` with a warning.
    pub fn parse(value: Option<&str>) -> Self {
        let v = value.map(str::trim).unwrap_or("auto");
        if v.eq_ignore_ascii_case("auto") {
            return Self::Auto;
        }
        if v.eq_ignore_ascii_case("igpu") {
            return Self::Igpu;
        }
        if let Some((vendor, device)) = v.split_once(':')
            && let (Some(vendor), Some(device)) = (parse_hex(vendor), parse_hex(device))
        {
            return Self::Pci(vendor, device);
        }
        log::warn!("config gpu = {v:?} is not auto, igpu or vendor:device; using auto");
        Self::Auto
    }
}

/// Map a PCI vendor ID to a vendor.
pub fn vendor_from_pci(id: u16) -> Option<Vendor> {
    match id {
        0x10de => Some(Vendor::Nvidia),
        0x1002 => Some(Vendor::Amd),
        0x8086 => Some(Vendor::Intel),
        _ => None,
    }
}

/// Parse a sysfs hex value such as `0x10de\n`.
fn parse_hex(text: &str) -> Option<u16> {
    let t = text.trim();
    u16::from_str_radix(t.strip_prefix("0x").unwrap_or(t), 16).ok()
}

/// Read the GPUs under `drm_root` (normally `/sys/class/drm`). Only
/// `card<N>` entries count; connectors (`card0-DP-1`) do not. The list is
/// sorted by card name and has no duplicates.
pub fn probe_drm(drm_root: &Path) -> Vec<PciGpu> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut cards: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("card")?;
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some((name, e.path()))
        })
        .collect();
    cards.sort();
    let mut out = Vec::new();
    for (_, path) in cards {
        let read = |f: &str| {
            std::fs::read_to_string(path.join("device").join(f))
                .ok()
                .and_then(|t| parse_hex(&t))
        };
        if let (Some(vendor_id), Some(device_id)) = (read("vendor"), read("device")) {
            let vram_bytes = std::fs::read_to_string(path.join("device/mem_info_vram_total"))
                .ok()
                .and_then(|t| t.trim().parse().ok());
            let gpu = PciGpu {
                vendor_id,
                device_id,
                vram_bytes,
            };
            if !out.contains(&gpu) {
                out.push(gpu);
            }
        }
    }
    out
}

/// Probe the system's hardware GPUs.
///
/// Linux reads `/sys/class/drm`; Windows enumerates DXGI 1.1 hardware adapters.
pub fn probe_system() -> Vec<PciGpu> {
    #[cfg(target_os = "linux")]
    {
        probe_drm(Path::new("/sys/class/drm"))
    }
    #[cfg(target_os = "windows")]
    {
        probe_dxgi()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "windows")]
fn probe_dxgi() -> Vec<PciGpu> {
    let mut out = Vec::new();
    for (_, gpu) in dxgi_adapters() {
        if !out.contains(&gpu) {
            out.push(gpu);
        }
    }
    out
}

/// The DXGI hardware adapters with their `EnumAdapters` index, in DXGI
/// order.
#[cfg(target_os = "windows")]
fn dxgi_adapters() -> Vec<(u32, PciGpu)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };

    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // `EnumAdapters1` fails with `DXGI_ERROR_NOT_FOUND` past the last one.
    for idx in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(idx) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        out.push((
            idx,
            PciGpu {
                vendor_id: desc.VendorId as u16,
                device_id: desc.DeviceId as u16,
                vram_bytes: Some(desc.DedicatedVideoMemory as u64),
            },
        ));
    }
    out
}

/// The graphics driver version of the PCI GPU `(vendor, device)`, for
/// caches that must reset after a driver update. Windows: the user-mode
/// driver version of its DXGI adapter (`a.b.c.d`). Linux: the kernel
/// release and the GPU module version. Empty when unknown.
pub fn driver_version(gpu: (u16, u16)) -> String {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
        use windows::core::Interface;
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return String::new();
        };
        for idx in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(idx) }) else {
                break;
            };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.VendorId as u16, desc.DeviceId as u16) != gpu {
                continue;
            }
            // SAFETY: a live adapter and the IID of a DXGI interface.
            return match unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) } {
                Ok(v) => {
                    let v = v as u64;
                    format!(
                        "{}.{}.{}.{}",
                        v >> 48,
                        (v >> 32) & 0xffff,
                        (v >> 16) & 0xffff,
                        v & 0xffff
                    )
                }
                Err(_) => String::new(),
            };
        }
        String::new()
    }
    #[cfg(target_os = "linux")]
    {
        let read = |p: &str| {
            std::fs::read_to_string(p)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let modules: &[&str] = match vendor_from_pci(gpu.0) {
            Some(Vendor::Nvidia) => &["nvidia"],
            Some(Vendor::Amd) => &["amdgpu"],
            Some(Vendor::Intel) => &["xe", "i915"],
            None => &["nvidia", "amdgpu", "i915", "xe"],
        };
        let module = modules
            .iter()
            .map(|m| read(&format!("/sys/module/{m}/version")))
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        format!("{}+{module}", read("/proc/sys/kernel/osrelease"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = gpu;
        String::new()
    }
}

/// The DXGI adapter index (`EnumAdapters` order, what FFmpeg's D3D11VA and
/// QSV devices take) of the PCI GPU `(vendor, device)`: the first adapter
/// with these IDs.
#[cfg(target_os = "windows")]
pub fn dxgi_adapter_index(gpu: (u16, u16)) -> Option<u32> {
    dxgi_adapters()
        .into_iter()
        .find(|(_, g)| (g.vendor_id, g.device_id) == gpu)
        .map(|(idx, _)| idx)
}

/// What the GPU encoders can do, from the live probe in `nyxov-encode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderCaps {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
    /// Most B-frames the HEVC encoder (H.264 without HEVC) accepts, up to
    /// the most that any profile asks for. `u32::MAX` when not probed
    /// (VA-API).
    pub max_bframes: u32,
}

impl EncoderCaps {
    /// Generation that these caps show, or `None` when they do not tell
    /// (the caller then uses the vendor baseline).
    ///
    /// - NVIDIA: AV1 encode is Ada or Blackwell, `ada`. HEVC with B-frames
    ///   is Turing TU10x/TU116 or Ampere (one encoder; only a PCI override
    ///   or the config picks `ampere`), `turing`. HEVC without B-frames is
    ///   Maxwell 2, Pascal, Volta and TU117, `volta_tu117` (Maxwell 2 lacks
    ///   HEVC 10-bit, which Nyxov does not use). H.264 only is Kepler or
    ///   Maxwell 1, `kepler`.
    /// - AMD: AV1 encode is VCN4 (RDNA3, Phoenix and later APUs) or VCN5,
    ///   `rdna3`; a PCI override picks `rdna4` (VA-API and AMF cannot tell
    ///   VCN4 from VCN5). H.264 only is VCE 1 to 3.1 (GCN 1 to 3), `gcn`.
    /// - Intel: AV1 encode is the Arc media block (Arc cards, Meteor Lake
    ///   and later iGPUs), `qsv`. Without AV1 the baseline decides.
    pub fn generation(&self, vendor: Vendor) -> Option<&'static str> {
        match vendor {
            Vendor::Nvidia if self.av1 => Some("ada"),
            Vendor::Nvidia if self.hevc && self.max_bframes == 0 => Some("volta_tu117"),
            Vendor::Nvidia if self.hevc => Some("turing"),
            Vendor::Nvidia if self.h264 => Some("kepler"),
            Vendor::Amd if self.av1 => Some("rdna3"),
            Vendor::Amd if self.h264 && !self.hevc => Some("gcn"),
            Vendor::Intel if self.av1 => Some("qsv"),
            _ => None,
        }
    }

    /// Fit the profile to these caps: the B-frame limit, and AV1 when no
    /// other codec opens (RX 7000 with a Mesa without H.264 and HEVC).
    pub fn limit(&self, rec: &mut Recommended) {
        rec.b_frames = rec.b_frames.min(self.max_bframes);
        if self.av1 && !self.hevc && !self.h264 {
            rec.codec = "av1".into();
        }
    }
}

/// FFmpeg's own words on a driver that is too old for its NVENC, from the
/// log of a `--probe-encoder` child.
pub fn driver_too_old(log: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for line in log.lines().filter(|l| l.contains(" ffmpeg: ")) {
        // `nyxov-daemon: ERROR ffmpeg: [hevc_nvenc @ 0x55d0] text`
        let text = line.rsplit("] ").next().unwrap_or(line).trim();
        let about = text.contains("Required: ") || text.starts_with("The minimum required");
        if about && !out.contains(&text) {
            out.push(text);
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// Generation to try when no PCI override matches and no live probe ran.
/// These are the reference baselines of each vendor. An AMD APU or an
/// Intel iGPU gets a 1080p60 profile, which older ones can run.
fn baseline_generation(gpu: &PciGpu, vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Nvidia => "turing",
        Vendor::Amd if !gpu.is_discrete() => "apu",
        Vendor::Amd => "rdna2",
        Vendor::Intel if !gpu.is_discrete() => "igpu",
        Vendor::Intel => "qsv",
    }
}

/// The GPU that encodes: the discrete GPU on a hybrid system.
///
/// Only GPUs of a known vendor count. Order: a GPU with an encoder first
/// (an RX 6500 XT loses to the iGPU), then a discrete GPU, then NVIDIA,
/// then the most dedicated VRAM, then the lowest card number.
pub fn pick_gpu(gpus: &[PciGpu]) -> Option<&PciGpu> {
    ranked_gpus(gpus).into_iter().next()
}

/// The GPUs of a known vendor in [`pick_gpu`] order. When the first one
/// has no encoder that opens, the next one encodes.
pub fn ranked_gpus(gpus: &[PciGpu]) -> Vec<&PciGpu> {
    let mut out: Vec<_> = gpus.iter().filter(|g| g.vendor().is_some()).collect();
    // A stable sort: equal ranks keep the card order.
    out.sort_by_key(|g| {
        (
            !g.has_encoder(),
            !g.is_discrete(),
            g.vendor() != Some(Vendor::Nvidia),
            std::cmp::Reverse(g.vram_bytes.unwrap_or(0)),
        )
    });
    out
}

/// The Auto pick. One GPU: that one. Several: the GPU that drives the
/// captured output (`display`, see [`display_gpu`]) when it has an encoder,
/// so frames need no copy between GPUs; else [`pick_gpu`].
pub fn auto_gpu(gpus: &[PciGpu], display: Option<(u16, u16)>) -> Option<&PciGpu> {
    display
        .and_then(|d| {
            gpus.iter().find(|g| {
                g.vendor().is_some() && g.has_encoder() && (g.vendor_id, g.device_id) == d
            })
        })
        .or_else(|| pick_gpu(gpus))
}

/// The GPU that drives the display, from the DRM connectors under
/// `drm_root`: the one GPU with a connected output. `None` when no GPU or
/// several have one (a laptop with an external monitor on the other GPU).
pub fn display_gpu_in(drm_root: &Path) -> Option<(u16, u16)> {
    let mut found: Option<(u16, u16)> = None;
    for e in std::fs::read_dir(drm_root).ok()?.flatten() {
        let name = e.file_name().into_string().ok()?;
        let Some((card, _)) = name.split_once('-') else {
            continue;
        };
        let connected =
            std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected");
        let read = |f: &str| {
            std::fs::read_to_string(drm_root.join(card).join("device").join(f))
                .ok()
                .and_then(|t| parse_hex(&t))
        };
        if connected && let (Some(v), Some(d)) = (read("vendor"), read("device")) {
            match found {
                Some(f) if f != (v, d) => return None,
                _ => found = Some((v, d)),
            }
        }
    }
    found
}

/// [`display_gpu_in`] on the system. Linux only; elsewhere `None`.
pub fn display_gpu() -> Option<(u16, u16)> {
    #[cfg(target_os = "linux")]
    {
        display_gpu_in(Path::new("/sys/class/drm"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The product name of a GPU, such as `GeForce RTX 2060 Rev. A`. Linux
/// reads `pci.ids`, Windows the DXGI description. `None` when unknown.
pub fn gpu_name(gpu: &PciGpu) -> Option<String> {
    type Names = Vec<((u16, u16), Option<String>)>;
    static CACHE: Mutex<Names> = Mutex::new(Vec::new());
    let id = (gpu.vendor_id, gpu.device_id);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, name)) = cache.iter().find(|(i, _)| *i == id) {
        return name.clone();
    }
    let name = read_gpu_name(gpu);
    cache.push((id, name.clone()));
    name
}

fn read_gpu_name(gpu: &PciGpu) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
        for idx in 0.. {
            let adapter = unsafe { factory.EnumAdapters1(idx) }.ok()?;
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.VendorId as u16, desc.DeviceId as u16) == (gpu.vendor_id, gpu.device_id) {
                let n = &desc.Description;
                let n = String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0)?]);
                return Some(n.trim().to_string()).filter(|n| !n.is_empty());
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        const PATHS: [&str; 3] = [
            "/usr/share/hwdata/pci.ids",
            "/usr/share/misc/pci.ids",
            "/usr/share/pci.ids",
        ];
        let text = PATHS.iter().find_map(|p| std::fs::read_to_string(p).ok())?;
        pci_ids_name(&text, gpu.vendor_id, gpu.device_id)
    }
}

#[cfg(not(target_os = "windows"))]
/// The device name in `pci.ids` text: the part in brackets when there is
/// one (`TU106 [GeForce RTX 2060 Rev. A]` gives `GeForce RTX 2060 Rev. A`).
fn pci_ids_name(text: &str, vendor: u16, device: u16) -> Option<String> {
    let vendor_line = format!("{vendor:04x}  ");
    let device_line = format!("\t{device:04x}  ");
    let mut lines = text.lines().skip_while(|l| !l.starts_with(&vendor_line));
    lines.next()?;
    let name = lines
        .take_while(|l| l.starts_with('\t') || l.is_empty() || l.starts_with('#'))
        .find_map(|l| l.strip_prefix(&device_line))?
        .trim();
    let inner = name
        .split_once('[')
        .and_then(|(_, r)| r.strip_suffix(']'))
        .unwrap_or(name);
    Some(inner.to_string())
}

/// The GPU of the config `choice`. A choice that matches no GPU of a known
/// vendor falls back to [`pick_gpu`] with a warning.
pub fn choose_gpu(gpus: &[PciGpu], choice: GpuChoice) -> Option<&PciGpu> {
    let mut known = gpus.iter().filter(|g| g.vendor().is_some());
    let found = match choice {
        GpuChoice::Auto => return auto_gpu(gpus, display_gpu()),
        GpuChoice::Igpu => known.find(|g| !g.is_discrete() && g.has_encoder()),
        GpuChoice::Pci(v, d) => known.find(|g| (g.vendor_id, g.device_id) == (v, d)),
    };
    if found.is_none() {
        log::warn!("config gpu: no GPU matches {choice:?}; using auto");
    }
    found.or_else(|| pick_gpu(gpus))
}

/// Pick a profile.
///
/// 1. `forced` (the config `profile` key) names a generation: it wins.
/// 2. Else the GPU from [`pick_gpu`]: its PCI override, else the generation
///    that the live `caps` show, else the vendor baseline generation.
pub fn resolve_profile<'a>(
    set: &'a ProfileSet,
    gpus: &[PciGpu],
    forced: Option<&str>,
    caps: Option<&EncoderCaps>,
) -> Option<&'a GpuProfile> {
    if let Some(generation) = forced {
        return set
            .profiles()
            .iter()
            .find(|p| p.architecture.generation.eq_ignore_ascii_case(generation));
    }
    let gpu = pick_gpu(gpus)?;
    let vendor = gpu.vendor()?;
    let pci = gpu.pci_id();
    caps.and_then(|c| c.generation(vendor))
        .and_then(|g| set.resolve(vendor, g, Some(&pci)))
        .or_else(|| set.resolve(vendor, baseline_generation(gpu, vendor), Some(&pci)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(root: &Path, name: &str, vendor: &str, device: &str) {
        let d = root.join(name).join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("vendor"), vendor).unwrap();
        std::fs::write(d.join("device"), device).unwrap();
    }

    #[test]
    fn reads_cards_and_skips_connectors() {
        let tmp = tempfile::tempdir().unwrap();
        card(tmp.path(), "card1", "0x10de\n", "0x1f08\n");
        card(tmp.path(), "card0", "0x8086\n", "0x9a49\n");
        card(tmp.path(), "card1-DP-1", "0x1002\n", "0x73bf\n");
        std::fs::create_dir_all(tmp.path().join("renderD128")).unwrap();
        let gpus = probe_drm(tmp.path());
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].vendor(), Some(Vendor::Intel));
        assert_eq!(gpus[1].pci_id(), "10de:1f08");
    }

    #[test]
    fn missing_root_is_empty() {
        assert!(probe_drm(Path::new("/nonexistent/drm")).is_empty());
    }

    #[test]
    fn resolves_override_baseline_and_forced() {
        let set = ProfileSet::builtin();
        let tu117 = PciGpu {
            vendor_id: 0x10de,
            device_id: 0x1f82,
            vram_bytes: None,
        };
        let p = resolve_profile(&set, &[tu117], None, None).unwrap();
        assert_eq!(p.architecture.generation, "volta_tu117");
        let unknown_nv = PciGpu {
            vendor_id: 0x10de,
            device_id: 0xffff,
            vram_bytes: None,
        };
        let p = resolve_profile(&set, &[unknown_nv], None, None).unwrap();
        assert_eq!(p.architecture.generation, "turing");
        let p = resolve_profile(&set, &[unknown_nv], Some("ada"), None).unwrap();
        assert_eq!(p.architecture.generation, "ada");
        let arm = PciGpu {
            vendor_id: 0x13b5,
            device_id: 1,
            vram_bytes: None,
        };
        assert!(resolve_profile(&set, &[arm], None, None).is_none());
    }

    fn caps(h264: bool, hevc: bool, av1: bool, max_bframes: u32) -> EncoderCaps {
        EncoderCaps {
            h264,
            hevc,
            av1,
            max_bframes,
        }
    }

    #[test]
    fn caps_map_to_generations() {
        use Vendor::*;
        assert_eq!(caps(true, true, true, 2).generation(Nvidia), Some("ada"));
        assert_eq!(
            caps(true, true, false, 2).generation(Nvidia),
            Some("turing")
        );
        assert_eq!(
            caps(true, true, false, 1).generation(Nvidia),
            Some("turing")
        );
        assert_eq!(
            caps(true, true, false, 0).generation(Nvidia),
            Some("volta_tu117")
        );
        // Kepler and Maxwell 1: H.264 only.
        assert_eq!(
            caps(true, false, false, 0).generation(Nvidia),
            Some("kepler")
        );
        assert_eq!(caps(false, false, false, 0).generation(Nvidia), None);
        // AMD VCN4 and VCN5 (desktop and APU): AV1.
        assert_eq!(
            caps(true, true, true, u32::MAX).generation(Amd),
            Some("rdna3")
        );
        // Polaris to RDNA2 and VCN 1-3 APUs: the baseline decides.
        assert_eq!(caps(true, true, false, u32::MAX).generation(Amd), None);
        // VCE 1-3.1: H.264 only.
        assert_eq!(
            caps(true, false, false, u32::MAX).generation(Amd),
            Some("gcn")
        );
        // Intel Arc media block (Arc cards, Meteor Lake and newer iGPUs).
        assert_eq!(
            caps(true, true, true, u32::MAX).generation(Intel),
            Some("qsv")
        );
        // Gen 7 to Xe-LP: the baseline decides.
        assert_eq!(caps(true, true, false, u32::MAX).generation(Intel), None);
        assert_eq!(caps(true, false, false, u32::MAX).generation(Intel), None);
    }

    #[test]
    fn every_caps_generation_has_a_profile() {
        let set = ProfileSet::builtin();
        for vendor in [Vendor::Nvidia, Vendor::Amd, Vendor::Intel] {
            for bits in 0..8u32 {
                for bf in [0, 2, u32::MAX] {
                    let c = caps(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bf);
                    if let Some(g) = c.generation(vendor) {
                        assert!(set.resolve(vendor, g, None).is_some(), "{vendor:?} {g}");
                    }
                }
            }
        }
    }

    #[test]
    fn caps_pick_profiles_for_every_class() {
        let set = ProfileSet::builtin();
        let pick = |g: PciGpu, c: EncoderCaps| {
            let p = resolve_profile(&set, &[g], None, Some(&c)).unwrap();
            (
                p.architecture.generation.as_str(),
                p.recommended.codec.as_str(),
                p.recommended.b_frames,
            )
        };
        let nv = gpu(0x10de, 0xffff, None);
        // GTX 980 / GTX 1080 / GTX 1650 TU117: HEVC, no B-frames.
        assert_eq!(
            pick(nv, caps(true, true, false, 0)),
            ("volta_tu117", "hevc", 0)
        );
        // GTX 750 Ti: H.264.
        assert_eq!(pick(nv, caps(true, false, false, 2)).0, "kepler");
        // RTX 3060: the Turing encoder.
        assert_eq!(pick(nv, caps(true, true, false, 2)), ("turing", "h264", 2));
        // RTX 5080: AV1.
        assert_eq!(pick(nv, caps(true, true, true, 2)).0, "ada");
        // RX 9070 XT: AV1 like VCN4, the PCI ID makes it rdna4.
        let rx9070 = gpu(0x1002, 0x7550, Some(16 << 30));
        assert_eq!(pick(rx9070, caps(true, true, true, u32::MAX)).0, "rdna4");
        assert_eq!(
            resolve_profile(&set, &[rx9070], None, None)
                .unwrap()
                .architecture
                .generation,
            "rdna4"
        );
        // RX 7900 XTX and a Radeon 780M APU: rdna3.
        let rx7900 = gpu(0x1002, 0x744c, Some(24 << 30));
        assert_eq!(pick(rx7900, caps(true, true, true, u32::MAX)).0, "rdna3");
        let apu = gpu(0x1002, 0x15bf, Some(512 << 20));
        assert_eq!(pick(apu, caps(true, true, true, u32::MAX)).0, "rdna3");
        // Cezanne: HEVC on the APU profile.
        assert_eq!(
            pick(apu, caps(true, true, false, u32::MAX)),
            ("apu", "hevc", 0)
        );
        // R9 290 / Carrizo: H.264 only.
        let hawaii = gpu(0x1002, 0x67b1, Some(4 << 30));
        assert_eq!(
            pick(hawaii, caps(true, false, false, u32::MAX)),
            ("gcn", "h264", 0)
        );
        assert_eq!(pick(apu, caps(true, false, false, u32::MAX)).0, "gcn");
        // RX 580: HEVC, the discrete baseline.
        let rx580 = gpu(0x1002, 0x67df, Some(8 << 30));
        assert_eq!(pick(rx580, caps(true, true, false, u32::MAX)).0, "rdna2");
        // Intel Meteor Lake iGPU: the Arc profile. Raptor Lake UHD 770: igpu.
        let mtl = gpu(0x8086, 0x7d55, None);
        assert_eq!(
            pick(mtl, caps(true, true, true, u32::MAX)),
            ("qsv", "hevc", 0)
        );
        let uhd770 = gpu(0x8086, 0xa780, None);
        assert_eq!(
            pick(uhd770, caps(true, true, false, u32::MAX)),
            ("igpu", "h264", 0)
        );
        // DG1 (Xe-LP card, no AV1): the discrete baseline.
        let dg1 = gpu(0x8086, 0x4905, None);
        assert_eq!(pick(dg1, caps(true, true, false, u32::MAX)).0, "qsv");
    }

    #[test]
    fn known_parts_without_an_encoder_rank_last() {
        let uhd = gpu(0x8086, 0x9a49, None);
        for (v, d) in [
            (0x10de, 0x1f97), // MX450
            (0x10de, 0x25aa), // MX570 A
            (0x10de, 0x1d13), // MX250
            (0x10de, 0x1c94), // MX350
            (0x1002, 0x7424), // RX 6300
        ] {
            let g = gpu(v, d, None);
            assert!(!g.has_encoder(), "{v:04x}:{d:04x}");
            assert_eq!(pick_gpu(&[g, uhd]), Some(&uhd));
            assert_eq!(ranked_gpus(&[g, uhd]), [&uhd, &g]);
        }
        // MX550 and MX570 have NVENC.
        for d in [0x1f9f, 0x25a6] {
            assert!(gpu(0x10de, d, None).has_encoder());
        }
    }

    #[test]
    fn caps_pick_the_profile() {
        let set = ProfileSet::builtin();
        let unknown_nv = gpu(0x10de, 0xffff, None);
        let pick = |c: EncoderCaps| {
            resolve_profile(&set, &[unknown_nv], None, Some(&c))
                .unwrap()
                .architecture
                .generation
                .clone()
        };
        assert_eq!(pick(caps(true, true, true, 2)), "ada");
        assert_eq!(pick(caps(true, true, false, 0)), "volta_tu117");
        // No signal: the baseline.
        assert_eq!(pick(caps(false, false, false, 0)), "turing");
        // A PCI override still wins over the caps.
        let tu117 = gpu(0x10de, 0x1f82, None);
        let p = resolve_profile(&set, &[tu117], None, Some(&caps(true, true, true, 2))).unwrap();
        assert_eq!(p.architecture.generation, "volta_tu117");
        // The config wins over the caps.
        let p = resolve_profile(
            &set,
            &[unknown_nv],
            Some("turing"),
            Some(&caps(true, true, true, 2)),
        )
        .unwrap();
        assert_eq!(p.architecture.generation, "turing");
    }

    fn gpu(vendor_id: u16, device_id: u16, vram_bytes: Option<u64>) -> PciGpu {
        PciGpu {
            vendor_id,
            device_id,
            vram_bytes,
        }
    }

    #[test]
    fn auto_prefers_the_gpu_that_drives_the_display() {
        let igpu = gpu(0x8086, 0x9a49, None);
        let rtx = gpu(0x10de, 0x1f08, None);
        let both = [igpu, rtx];
        // Laptop: the display hangs on the iGPU.
        assert_eq!(auto_gpu(&both, Some((0x8086, 0x9a49))), Some(&igpu));
        // Desktop: the monitor is on the dGPU.
        assert_eq!(auto_gpu(&both, Some((0x10de, 0x1f08))), Some(&rtx));
        // Unknown display, or one that matches no GPU: today's rank.
        assert_eq!(auto_gpu(&both, None), Some(&rtx));
        assert_eq!(auto_gpu(&both, Some((0x1002, 1))), Some(&rtx));
        // One GPU: that one.
        assert_eq!(auto_gpu(&[igpu], None), Some(&igpu));
        assert_eq!(auto_gpu(&[igpu], Some((0x10de, 1))), Some(&igpu));
        // A display GPU without an encoder loses to the ranking.
        let rx = gpu(0x1002, 0x743f, Some(4 << 30));
        assert_eq!(auto_gpu(&[igpu, rx], Some((0x1002, 0x743f))), Some(&igpu));
        assert_eq!(auto_gpu(&[], Some((0x10de, 1))), None);
    }

    #[test]
    fn display_gpu_is_the_one_with_a_connected_output() {
        let root = std::env::temp_dir().join(format!("nyxov-drm-{}", std::process::id()));
        let card = |n: &str, vendor: &str, device: &str, status: &[(&str, &str)]| {
            let dev = root.join(n).join("device");
            std::fs::create_dir_all(&dev).unwrap();
            std::fs::write(dev.join("vendor"), vendor).unwrap();
            std::fs::write(dev.join("device"), device).unwrap();
            for (c, s) in status {
                let dir = root.join(format!("{n}-{c}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("status"), s).unwrap();
            }
        };
        card("card0", "0x8086\n", "0x9a49\n", &[("eDP-1", "connected\n")]);
        card(
            "card1",
            "0x10de\n",
            "0x1f08\n",
            &[("DP-1", "disconnected\n")],
        );
        assert_eq!(display_gpu_in(&root), Some((0x8086, 0x9a49)));
        // An external monitor on the other GPU: no single answer.
        card(
            "card1",
            "0x10de\n",
            "0x1f08\n",
            &[("HDMI-A-1", "connected\n")],
        );
        assert_eq!(display_gpu_in(&root), None);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(display_gpu_in(&root), None);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn pci_ids_gives_the_marketing_name() {
        let text = "# list\n8086  Intel Corporation\n\t9a49  TigerLake-LP GT2 [Iris Xe Graphics]\n\
                    10de  NVIDIA Corporation\n\t1f08  TU106 [GeForce RTX 2060 Rev. A]\n\t1f09  GP100\n\n\
                    1234  Other\n\t1f0a  Wrong\n";
        assert_eq!(
            pci_ids_name(text, 0x10de, 0x1f08).as_deref(),
            Some("GeForce RTX 2060 Rev. A")
        );
        assert_eq!(pci_ids_name(text, 0x10de, 0x1f09).as_deref(), Some("GP100"));
        assert_eq!(pci_ids_name(text, 0x10de, 0x1f0a), None);
        assert_eq!(pci_ids_name(text, 0x1002, 1), None);
    }

    #[test]
    fn hybrid_picks_the_discrete_gpu() {
        let set = ProfileSet::builtin();
        // Ryzen iGPU on card0, RTX 2060 on card1.
        let igpu = gpu(0x1002, 0x1638, Some(512 << 20));
        let rtx = gpu(0x10de, 0x1f08, None);
        assert_eq!(pick_gpu(&[igpu, rtx]), Some(&rtx));
        assert_eq!(pick_gpu(&[rtx, igpu]), Some(&rtx));
        let p = resolve_profile(&set, &[igpu, rtx], None, None).unwrap();
        assert_eq!(p.architecture.vendor, Vendor::Nvidia);
        // Intel iGPU on card0, NVIDIA on card1.
        let intel = gpu(0x8086, 0x9a49, None);
        assert_eq!(pick_gpu(&[intel, rtx]), Some(&rtx));
        // AMD iGPU and AMD dGPU: the larger VRAM wins.
        let rx = gpu(0x1002, 0x73bf, Some(16 << 30));
        assert_eq!(pick_gpu(&[igpu, rx]), Some(&rx));
        // Unknown vendors are skipped.
        let arm = gpu(0x13b5, 1, None);
        assert_eq!(pick_gpu(&[arm, intel]), Some(&intel));
        assert_eq!(pick_gpu(&[arm]), None);
        // Equal rank: the first card stays.
        let a = gpu(0x8086, 1, None);
        let b = gpu(0x8086, 2, None);
        assert_eq!(pick_gpu(&[a, b]), Some(&a));
    }

    #[test]
    fn discrete_with_an_encoder_beats_the_igpu() {
        // Ryzen APU (512 MiB) + Intel Arc A770 (no VRAM file on Linux).
        let apu = gpu(0x1002, 0x1638, Some(512 << 20));
        let arc = gpu(0x8086, 0x56a0, None);
        assert!(arc.is_discrete() && !apu.is_discrete());
        assert_eq!(pick_gpu(&[apu, arc]), Some(&arc));
        // Intel iGPU + AMD dGPU.
        let uhd = gpu(0x8086, 0x9bc5, None);
        let rx = gpu(0x1002, 0x73bf, Some(16 << 30));
        assert_eq!(pick_gpu(&[uhd, rx]), Some(&rx));
        // An RX 6500 XT has no encoder: the iGPU encodes.
        let navi24 = gpu(0x1002, 0x743f, Some(4 << 30));
        assert!(navi24.is_discrete() && !navi24.has_encoder());
        assert_eq!(pick_gpu(&[navi24, uhd]), Some(&uhd));
        assert_eq!(pick_gpu(&[apu, navi24]), Some(&apu));
        // Alone, it is still the GPU (software encode can use it).
        assert_eq!(pick_gpu(&[navi24]), Some(&navi24));
        // Windows: an Intel iGPU reports a little dedicated memory.
        let uhd_win = gpu(0x8086, 0x9bc5, Some(128 << 20));
        assert_eq!(pick_gpu(&[uhd_win, arc]), Some(&arc));
    }

    #[test]
    fn parses_the_gpu_choice() {
        assert_eq!(GpuChoice::parse(None), GpuChoice::Auto);
        assert_eq!(GpuChoice::parse(Some("AUTO")), GpuChoice::Auto);
        assert_eq!(GpuChoice::parse(Some(" igpu ")), GpuChoice::Igpu);
        assert_eq!(
            GpuChoice::parse(Some("8086:9A49")),
            GpuChoice::Pci(0x8086, 0x9a49)
        );
        assert_eq!(
            GpuChoice::parse(Some("0x10de:0x1f08")),
            GpuChoice::Pci(0x10de, 0x1f08)
        );
        for bad in ["", "dgpu", "8086", "8086:", "zzzz:1", "10de:12345"] {
            assert_eq!(GpuChoice::parse(Some(bad)), GpuChoice::Auto, "{bad}");
        }
    }

    #[test]
    fn choice_picks_the_gpu_or_falls_back() {
        let uhd = gpu(0x8086, 0x9bc5, None);
        let rtx = gpu(0x10de, 0x1f08, None);
        let gpus = [uhd, rtx];
        assert_eq!(choose_gpu(&gpus, GpuChoice::Auto), Some(&rtx));
        assert_eq!(choose_gpu(&gpus, GpuChoice::Igpu), Some(&uhd));
        assert_eq!(
            choose_gpu(&gpus, GpuChoice::Pci(0x8086, 0x9bc5)),
            Some(&uhd)
        );
        // No match: auto.
        assert_eq!(choose_gpu(&gpus, GpuChoice::Pci(0x1002, 1)), Some(&rtx));
        assert_eq!(choose_gpu(&[rtx], GpuChoice::Igpu), Some(&rtx));
        // A GPU of an unknown vendor is never chosen.
        let arm = gpu(0x13b5, 1, None);
        assert_eq!(choose_gpu(&[arm], GpuChoice::Pci(0x13b5, 1)), None);
    }

    #[test]
    fn integrated_gpus_fall_back_to_1080p60() {
        let set = ProfileSet::builtin();
        let gen_of = |g: PciGpu, c: Option<EncoderCaps>| {
            let p = resolve_profile(&set, &[g], None, c.as_ref()).unwrap();
            (
                p.architecture.generation.as_str(),
                p.recommended.codec.as_str(),
                p.recommended.max_resolution.as_str(),
                p.recommended.fps,
            )
        };
        let uhd = gpu(0x8086, 0x9bc5, None);
        assert_eq!(gen_of(uhd, None), ("igpu", "h264", "1080p", 60));
        let apu = gpu(0x1002, 0x1638, Some(512 << 20));
        assert_eq!(gen_of(apu, None), ("apu", "hevc", "1080p", 60));
        // An APU without AV1 encode keeps the APU profile.
        assert_eq!(
            gen_of(apu, Some(caps(true, true, false, u32::MAX))).0,
            "apu"
        );
        // Discrete cards keep their baselines.
        assert_eq!(gen_of(gpu(0x8086, 0x56a0, None), None).0, "qsv");
        assert_eq!(gen_of(gpu(0x1002, 0x73bf, Some(16 << 30)), None).0, "rdna2");
    }

    #[test]
    fn reads_vram_from_sysfs() {
        let tmp = tempfile::tempdir().unwrap();
        card(tmp.path(), "card0", "0x1002\n", "0x1638\n");
        std::fs::write(
            tmp.path().join("card0/device/mem_info_vram_total"),
            "536870912\n",
        )
        .unwrap();
        card(tmp.path(), "card1", "0x10de\n", "0x1f08\n");
        let gpus = probe_drm(tmp.path());
        assert_eq!(gpus[0].vram_bytes, Some(536_870_912));
        assert_eq!(gpus[1].vram_bytes, None);
        assert_eq!(pick_gpu(&gpus), Some(&gpus[1]));
    }

    #[test]
    fn reads_the_driver_that_nvenc_needs() {
        let old = "nyxov-daemon: ERROR ffmpeg: [h264_nvenc @ 0x55d0] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0\n\
                   nyxov-daemon: ERROR ffmpeg: [h264_nvenc @ 0x55d0] The minimum required Nvidia driver for nvenc is 610.00 or newer\n\
                   nyxov-daemon: ERROR ffmpeg: [hevc_nvenc @ 0x55e0] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0\n";
        assert_eq!(
            driver_too_old(old).as_deref(),
            Some(
                "Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0 \
                 The minimum required Nvidia driver for nvenc is 610.00 or newer"
            )
        );
        let other = "nyxov-daemon: ERROR ffmpeg: [av1_nvenc @ 0x1] Codec not supported\n";
        assert_eq!(driver_too_old(other), None);
    }
}
