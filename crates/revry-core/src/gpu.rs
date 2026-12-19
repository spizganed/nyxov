//! GPU prober: PCI IDs from `/sys/class/drm`, and the profile pick.
//!
//! The prober reads `card*/device/vendor` and `card*/device/device`.
//! The live encoder probe lives in `revry-encode` (it opens real encoders
//! through FFmpeg). Its result, [`EncoderCaps`], comes in here as plain data.

use std::path::Path;

use crate::profile::{GpuProfile, ProfileSet, Vendor};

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
    /// The vendor, if Revry knows it.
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

/// GPUs without a video encoder: Navi 24 (RX 6300, 6400, 6500 XT) and
/// GP108 (GT 1030).
const NO_ENCODER: &[(u16, u16)] = &[(0x1002, 0x743f), (0x10de, 0x1d01)];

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
        let _ = gpu;
        let read = |p: &str| {
            std::fs::read_to_string(p)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let module = ["nvidia", "amdgpu", "i915", "xe"]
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

/// What the GPU encoders can do, from the live probe in `revry-encode`.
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
    /// - NVIDIA: AV1 encode is Ada or newer. Else HEVC with B-frames is
    ///   Turing or newer (Ampere has the same encoder as Turing, so only a
    ///   PCI override or the config picks `ampere`). HEVC without B-frames
    ///   is the `volta_tu117` encoder (also Pascal).
    /// - AMD: AV1 encode is VCN4 or newer, `rdna3`.
    /// - Intel: no caps change the profile.
    pub fn generation(&self, vendor: Vendor) -> Option<&'static str> {
        match vendor {
            Vendor::Nvidia if self.av1 => Some("ada"),
            Vendor::Nvidia if self.hevc && self.max_bframes == 0 => Some("volta_tu117"),
            Vendor::Nvidia if self.hevc => Some("turing"),
            Vendor::Amd if self.av1 => Some("rdna3"),
            _ => None,
        }
    }
}

/// Generation to try when no PCI override matches and no live probe ran.
/// These are the reference baselines of each vendor. An AMD APU or an
/// Intel iGPU gets a 1080p60 H.264 profile, which older ones can run.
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
    gpus.iter()
        .filter(|g| g.vendor().is_some())
        .min_by_key(|g| {
            (
                !g.has_encoder(),
                !g.is_discrete(),
                g.vendor() != Some(Vendor::Nvidia),
                std::cmp::Reverse(g.vram_bytes.unwrap_or(0)),
            )
        })
}

/// The GPU of the config `choice`. A choice that matches no GPU of a known
/// vendor falls back to [`pick_gpu`] with a warning.
pub fn choose_gpu(gpus: &[PciGpu], choice: GpuChoice) -> Option<&PciGpu> {
    let mut known = gpus.iter().filter(|g| g.vendor().is_some());
    let found = match choice {
        GpuChoice::Auto => return pick_gpu(gpus),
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
        assert_eq!(caps(true, false, false, 0).generation(Nvidia), None);
        assert_eq!(
            caps(true, true, true, u32::MAX).generation(Amd),
            Some("rdna3")
        );
        assert_eq!(caps(true, true, false, u32::MAX).generation(Amd), None);
        assert_eq!(caps(true, true, true, u32::MAX).generation(Intel), None);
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
        assert_eq!(pick(caps(true, false, false, 0)), "turing");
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
    fn integrated_gpus_fall_back_to_1080p60_h264() {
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
        assert_eq!(gen_of(apu, None), ("apu", "h264", "1080p", 60));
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
}
