//! Which adapter to draw with when one GPU is listed through two versions of one driver.
//!
//! On Windows the Vulkan loader takes one driver from each display adapter's driver package. A PC
//! whose GPUs were installed from different packages of one vendor (a laptop with an integrated
//! and a discrete AMD GPU, the first on the manufacturer's old package and the second on a current
//! one) loads two versions of that driver, and the newer GPU is listed once through each. wgpu
//! takes the first entry of the device type it prefers, which is whichever version the loader
//! listed first; a window drawn through the stale one kills the process inside the driver
//! (`amdvlk64.dll`, 0xc0000005), where no Rust error handling runs.
//!
//! [`choose`] is wgpu's own rule (`Instance::request_adapter`: the adapters that can draw to the
//! surface, by device type for the power preference, then as enumerated) with one addition: when
//! the adapter that rule picks is listed again by the same driver, the entry exposing the most
//! features is used, i.e. the newer version. Without such a duplicate the choice is wgpu's own.
//! Entries of one GPU from different drivers (RADV and AMDVLK, a vendor's driver and Dozen) are
//! left alone: those are installed side by side on purpose, and wgpu's order between them stays.
//!
//! One more exception: an Intel Gen 9 to Gen 11 integrated GPU draws through its DirectX 12 entry
//! rather than Vulkan ([`intel_gen9_to_gen11`]). Intel's Vulkan driver for them (`igvk64.dll`)
//! dies with 0xc0000005 when the device is created (#512, #1425), after the adapters are listed, so
//! choosing the other entry here avoids it.

use std::cmp::Reverse;
use std::fmt;

use wgpu::{Adapter, Backend, DeviceType, PowerPreference, Surface};

/// One enumerated adapter as plain data, so that [`choose`] is a pure function tests run without
/// a GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub backend: Backend,
    pub device_type: DeviceType,
    /// PCI vendor and device ids; both zero when the backend reports none (OpenGL).
    pub vendor: u32,
    pub device: u32,
    /// PCI bus id such as `0000:03:00.0`; empty when the driver reports none.
    pub pci_bus_id: String,
    /// The driver's name (Vulkan) or version (DirectX 12).
    pub driver: String,
    /// More about the driver, for the log.
    pub driver_info: String,
    /// How many wgpu features the driver exposes; a newer version of one driver exposes more.
    pub features: u32,
    /// Whether the surface can be drawn through this adapter (true without a surface).
    pub usable: bool,
}

impl Candidate {
    pub fn of(adapter: &Adapter, surface: Option<&Surface<'_>>) -> Self {
        let info = adapter.get_info();
        Candidate {
            name: info.name,
            backend: info.backend,
            device_type: info.device_type,
            vendor: info.vendor,
            device: info.device,
            pci_bus_id: info.device_pci_bus_id,
            driver: info.driver,
            driver_info: info.driver_info,
            features: adapter.features().bits().0.iter().map(|word| word.count_ones()).sum(),
            usable: surface.is_none_or(|s| adapter.is_surface_supported(s)),
        }
    }
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.device_type {
            DeviceType::DiscreteGpu => "discrete GPU",
            DeviceType::IntegratedGpu => "integrated GPU",
            DeviceType::VirtualGpu => "virtual GPU",
            DeviceType::Cpu => "software",
            DeviceType::Other => "unknown type",
        };
        let driver = format!("{} {}", self.driver, self.driver_info);
        write!(f, "\"{}\" ({:?}, {kind}, driver {}, {} features", self.name, self.backend, driver.trim(), self.features)?;
        if !self.pci_bus_id.is_empty() {
            write!(f, ", bus {}", self.pci_bus_id)?;
        }
        if !self.usable {
            write!(f, ", cannot draw to the window")?;
        }
        write!(f, ")")
    }
}

/// Whether `a` and `b` are one GPU listed twice by one driver, i.e. through two installed
/// versions of it: the same backend, device type, PCI vendor and device and driver name, and the
/// same bus id when both report one. Adapters without PCI ids (OpenGL reports zeros) are never
/// the same: two of them cannot be told apart.
fn same_gpu_and_driver(a: &Candidate, b: &Candidate) -> bool {
    let identified = a.vendor != 0 || a.device != 0;
    let same_bus = a.pci_bus_id.is_empty() || b.pci_bus_id.is_empty() || a.pci_bus_id == b.pci_bus_id;
    identified && a.backend == b.backend && a.device_type == b.device_type && a.vendor == b.vendor && a.device == b.device && a.driver == b.driver && same_bus
}

/// wgpu's device type order for `power` (wgpu-core's `Instance::request_adapter`): lower first.
/// Without a preference the adapters stay as enumerated.
fn type_order(device_type: DeviceType, power: PowerPreference) -> u8 {
    let prefer_integrated = match power {
        PowerPreference::LowPower => true,
        PowerPreference::HighPerformance => false,
        PowerPreference::None => return 0,
    };
    match device_type {
        DeviceType::DiscreteGpu if prefer_integrated => 2,
        DeviceType::IntegratedGpu if prefer_integrated => 1,
        DeviceType::DiscreteGpu => 1,
        DeviceType::IntegratedGpu => 2,
        DeviceType::Other => 3,
        DeviceType::VirtualGpu => 4,
        DeviceType::Cpu => 5,
    }
}

/// The index of the adapter wgpu's `request_adapter` picks: the first usable one of the best
/// device type for `power`. `None` without a usable adapter.
fn wgpu_choice(candidates: &[Candidate], power: PowerPreference) -> Option<usize> {
    let usable = candidates.iter().enumerate().filter(|(_, c)| c.usable);
    usable.min_by_key(|(index, c)| (type_order(c.device_type, power), *index)).map(|(index, _)| index)
}

/// A wgpu instance over the native backends (Vulkan, Metal, DX12), and OpenGL except on Windows.
/// There GL starts a WGL context thread inside the vendor driver (NVIDIA's `nvoglv64` is both its
/// GL driver and its Vulkan ICD); instances created and devices dropped concurrently then deadlock
/// in that driver (#3418). Elsewhere GL stays, for machines where it is the only working backend.
pub(crate) fn native_instance() -> wgpu::Instance {
    wgpu::Instance::new(native_descriptor())
}

/// [`native_instance`]'s descriptor. wgpu's environment variables apply to its flags and backend
/// options, as they do to the window's instance: `WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER=1`
/// lists a Vulkan driver that reports no conformance version, such as Mesa's Dozen (the only one on
/// WSL2), and `WGPU_VALIDATION`, `WGPU_DX12_COMPILER` and the others work here too. The backends stay
/// as above: `WGPU_BACKEND` narrows the adapters chosen from them instead (`ExportRenderer::new`).
fn native_descriptor() -> wgpu::InstanceDescriptor {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = if cfg!(windows) { wgpu::Backends::PRIMARY } else { wgpu::Backends::PRIMARY | wgpu::Backends::GL };
    desc.flags = desc.flags.with_env();
    desc.backend_options = desc.backend_options.with_env();
    desc
}

/// The index of the adapter to draw with: `wgpu_choice`, or the entry exposing the most
/// features among those that are the same GPU listed by the same driver (the first of them when
/// several expose as many). `None` without a usable adapter.
pub fn choose(candidates: &[Candidate], power: PowerPreference) -> Option<usize> {
    let first = wgpu_choice(candidates, power)?;
    let Some(preferred) = candidates.get(first) else {
        return Some(first);
    };
    if let Some(dx12) = dx12_instead(candidates, preferred) {
        return Some(dx12);
    }
    let versions = candidates.iter().enumerate().filter(|(_, c)| c.usable && same_gpu_and_driver(preferred, c));
    versions.max_by_key(|(index, c)| (c.features, Reverse(*index))).map(|(index, _)| index).or(Some(first))
}

/// [`choose`] restricted to the usable adapters whose name contains `name` (any case, as
/// `WGPU_ADAPTER_NAME` asks): the named GPU wins over the power preference, and within it
/// [`choose`] orders its entries as usual. No name, an empty one, or no usable match leaves
/// the choice to `power`. Automatic selection never takes a software (`Cpu`) adapter while a
/// hardware one can draw; naming one explicitly is a deliberate request for it.
pub fn choose_named(candidates: &[Candidate], power: PowerPreference, name: Option<&str>) -> Option<usize> {
    let want = name.map(str::to_lowercase).filter(|n| !n.is_empty());
    let asked_software =
        want.as_deref().is_some_and(|w| candidates.iter().any(|c| c.usable && c.device_type == DeviceType::Cpu && c.name.to_lowercase().contains(w)));
    let hardware_draws = candidates.iter().any(|c| c.usable && c.device_type != DeviceType::Cpu);
    let pool: Vec<usize> = if asked_software || !hardware_draws {
        (0..candidates.len()).collect()
    } else {
        candidates.iter().enumerate().filter(|(_, c)| c.device_type != DeviceType::Cpu).map(|(index, _)| index).collect()
    };
    let subset: Vec<Candidate> = pool.iter().filter_map(|&index| candidates.get(index).cloned()).collect();
    if let Some(want) = want.as_deref() {
        let matched: Vec<usize> = subset
            .iter()
            .enumerate()
            .filter(|(_, c)| c.usable && c.name.to_lowercase().contains(want))
            .filter_map(|(position, _)| pool.get(position).copied())
            .collect();
        if !matched.is_empty() {
            let named: Vec<Candidate> = matched.iter().filter_map(|&index| candidates.get(index).cloned()).collect();
            if let Some(chosen) = choose(&named, power).and_then(|index| matched.get(index).copied()) {
                return Some(chosen);
            }
        }
    }
    choose(&subset, power).and_then(|index| pool.get(index).copied())
}

/// PCI vendor id of Intel.
const INTEL: u32 = 0x8086;

/// Whether `device` is an Intel Gen 9 to Gen 11 integrated GPU: 6th to 10th generation Core, and
/// the Atom, Pentium and Celeron graphics of those years (Skylake, Broxton, Gemini Lake, Kaby
/// Lake, Coffee Lake, Whiskey Lake, Comet Lake, Cannon Lake, Ice Lake, Elkhart Lake, Jasper Lake),
/// by the PCI device ids of Linux's `include/drm/intel/pciids.h`: these prefixes hold those
/// families and no others, except `0x0a84` (Broxton), whose prefix Haswell shares.
///
/// Their Windows Vulkan driver dies with 0xc0000005 in `igvk64.dll` when a device is created, on
/// every version reported, from 25.20.100.6576 (2019) to 31.0.101.2145, the legacy branch that is
/// the last driver Intel ships for them (#512, #1425). DirectX 12 works on the same GPUs.
pub fn intel_gen9_to_gen11(device: u32) -> bool {
    matches!(device >> 8, 0x19 | 0x1a | 0x31 | 0x3e | 0x45 | 0x4e | 0x59 | 0x5a | 0x87 | 0x8a | 0x9b) || device == 0x0a84
}

/// For an Intel Gen 9 to Gen 11 integrated GPU wgpu would draw with through Vulkan, the index of
/// the same GPU's usable DirectX 12 entry, if there is one.
fn dx12_instead(candidates: &[Candidate], preferred: &Candidate) -> Option<usize> {
    let crashes = preferred.backend == Backend::Vulkan
        && preferred.device_type == DeviceType::IntegratedGpu
        && preferred.vendor == INTEL
        && intel_gen9_to_gen11(preferred.device);
    if !crashes {
        return None;
    }
    candidates.iter().position(|c| c.usable && c.backend == Backend::Dx12 && c.vendor == INTEL && c.device == preferred.device)
}

/// Shared body of [`pick`] and [`pick_named`].
fn pick_from(adapters: &[Adapter], surface: Option<&Surface<'_>>, power: PowerPreference, name: Option<&str>) -> Result<Adapter, String> {
    let candidates: Vec<Candidate> = adapters.iter().map(|a| Candidate::of(a, surface)).collect();
    for candidate in &candidates {
        log::info!("graphics adapter available: {candidate}");
    }
    if let Some(asked) = name.filter(|n| !n.is_empty()) {
        let want = asked.to_lowercase();
        let named: Vec<&Candidate> = candidates.iter().filter(|c| c.name.to_lowercase().contains(&want)).collect();
        if named.is_empty() {
            log::warn!("WGPU_ADAPTER_NAME={asked}: no graphics adapter has that in its name");
        } else if !named.iter().any(|c| c.usable) {
            log::warn!("WGPU_ADAPTER_NAME={asked}: the matching adapters cannot draw to the window; choosing by power preference");
        }
    }
    let listed = || candidates.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let index = choose_named(&candidates, power, name).ok_or_else(|| format!("no usable graphics adapter among {}: {}", candidates.len(), listed()))?;
    let (Some(chosen), Some(adapter)) = (candidates.get(index), adapters.get(index)) else {
        return Err(format!("graphics adapter {index} of {} is missing", adapters.len()));
    };
    let others = candidates.iter().enumerate().filter(|(i, c)| *i != index && c.usable && same_gpu_and_driver(chosen, c)).count();
    if others > 0 {
        log::warn!(
            "{:?} lists \"{}\" {} times: several versions of its driver are installed, and a window drawn through a stale one can crash. Using the one with the most features; installing one driver package for every GPU removes the others.",
            chosen.backend,
            chosen.name,
            others.saturating_add(1)
        );
    }
    if let Some(wgpu_own) = wgpu_choice(&candidates, power).and_then(|i| candidates.get(i))
        && wgpu_own.backend == Backend::Vulkan
        && chosen.backend == Backend::Dx12
    {
        log::warn!("Intel's Vulkan driver for \"{}\" crashes when the device is created (#512): drawing through DirectX 12", wgpu_own.name);
    }
    log::info!("graphics adapter chosen: {chosen}");
    Ok(adapter.clone())
}

/// [`choose`] over enumerated adapters, as egui-wgpu's `native_adapter_selector` for the window
/// (`surface`), and for the off-screen export device (no surface). The adapters and the choice go
/// to the log.
pub fn pick(adapters: &[Adapter], surface: Option<&Surface<'_>>, power: PowerPreference) -> Result<Adapter, String> {
    pick_from(adapters, surface, power, None)
}

/// [`pick`] with [`choose_named`]'s name: the window's selector, for a person who asked for one
/// adapter by part of its name.
pub fn pick_named(adapters: &[Adapter], surface: Option<&Surface<'_>>, power: PowerPreference, name: Option<&str>) -> Result<Adapter, String> {
    pick_from(adapters, surface, power, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::Backend::{Dx12, Gl, Vulkan};
    use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other};
    use wgpu::PowerPreference::{HighPerformance, LowPower};

    const AMD: u32 = 0x1002;
    const RX_6800M: u32 = 0x73df;
    const RADEON_IGPU: u32 = 0x1638;
    const POWERS: [PowerPreference; 3] = [PowerPreference::None, LowPower, HighPerformance];

    #[expect(clippy::too_many_arguments, reason = "one line per adapter in the listings below")]
    fn gpu(
        name: &str,
        backend: Backend,
        device_type: DeviceType,
        vendor: u32,
        device: u32,
        bus: &str,
        driver: &str,
        driver_info: &str,
        features: u32,
    ) -> Candidate {
        Candidate {
            name: name.into(),
            backend,
            device_type,
            vendor,
            device,
            pci_bus_id: bus.into(),
            driver: driver.into(),
            driver_info: driver_info.into(),
            features,
            usable: true,
        }
    }

    /// An ASUS G513QY as wgpu 30 lists it: the integrated Radeon is on the manufacturer's 2021
    /// driver package and the RX 6800M on a 2026 one, so the Vulkan loader has both versions of
    /// AMD's driver, and the 2021 one lists the RX 6800M first. A window drawn through that entry
    /// died inside `amdvlk64.dll` (0xc0000005) on every launch.
    fn g513qy() -> Vec<Candidate> {
        let amd = "AMD proprietary driver";
        vec![
            gpu("AMD Radeon RX 6800M", Vulkan, DiscreteGpu, AMD, RX_6800M, "", amd, "26.9.2", 60),
            gpu("AMD Radeon RX 6800M", Vulkan, DiscreteGpu, AMD, RX_6800M, "", amd, "26.9.2 (AMD proprietary shader compiler)", 68),
            gpu("AMD Radeon(TM) Graphics", Vulkan, IntegratedGpu, AMD, RADEON_IGPU, "", amd, "21.30.02.13", 56),
            gpu("AMD Radeon RX 6800M", Dx12, DiscreteGpu, AMD, RX_6800M, "0000:03:00.0", "32.0.21045.11001", "", 36),
            gpu("AMD Radeon(TM) Graphics", Dx12, IntegratedGpu, AMD, RADEON_IGPU, "0000:08:00.0", "30.0.13002.13003", "", 36),
            gpu("Microsoft Basic Render Driver", Dx12, Cpu, 0x1414, 0x8c, "", "10.0.26100.9549", "", 36),
        ]
    }

    #[test]
    fn a_gpu_listed_through_two_versions_of_its_driver_draws_with_the_newer_one() {
        let adapters = g513qy();
        // the window asks for high performance; `WGPU_POWER_PREF=none` for no preference
        for power in [HighPerformance, PowerPreference::None] {
            assert_eq!(wgpu_choice(&adapters, power), Some(0), "wgpu takes the stale entry, which crashed");
            assert_eq!(choose(&adapters, power), Some(1));
        }
        // whichever version the loader lists first
        let mut newer_first = adapters.clone();
        newer_first.swap(0, 1);
        assert_eq!(choose(&newer_first, HighPerformance), Some(0));
        // two entries exposing as much: wgpu's, the first
        let mut equal = adapters.clone();
        if let Some(c) = equal.get_mut(1) {
            c.features = 60;
        }
        assert_eq!(choose(&equal, HighPerformance), Some(0));
        // three versions: the one exposing the most
        let mut three = adapters.clone();
        three.insert(1, gpu("AMD Radeon RX 6800M", Vulkan, DiscreteGpu, AMD, RX_6800M, "", "AMD proprietary driver", "24.1.1", 64));
        assert_eq!(choose(&three, HighPerformance), Some(2));
    }

    #[test]
    fn a_newer_version_never_overtakes_another_gpu_or_backend() {
        // low power: the integrated GPU, as wgpu picks, whatever the discrete one is listed as
        assert_eq!(choose(&g513qy(), LowPower), Some(2));
        // DirectX 12 enumerated first: its entry of the GPU stays the choice
        let mut dx12_first = g513qy();
        dx12_first.rotate_left(3);
        for power in [HighPerformance, PowerPreference::None] {
            assert_eq!(choose(&dx12_first, power), Some(0));
        }
        assert_eq!(choose(&dx12_first, LowPower), wgpu_choice(&dx12_first, LowPower));
    }

    #[test]
    fn without_two_versions_of_one_driver_the_choice_is_wgpus() {
        let nvidia = |backend, bus, driver, features| gpu("NVIDIA GeForce RTX 4070", backend, DiscreteGpu, 0x10de, 0x2786, bus, driver, "", features);
        let intel = |backend, bus, driver, features| gpu("Intel(R) UHD Graphics 770", backend, IntegratedGpu, 0x8086, 0x4680, bus, driver, "", features);
        let radeon = |bus, driver, features| gpu("AMD Radeon RX 7900 XT", Vulkan, DiscreteGpu, AMD, 0x744c, bus, driver, "", features);
        let gl = |name: &str, features| gpu(name, Gl, Other, 0, 0, "", "", "", features);
        let without = |skip: usize| g513qy().into_iter().enumerate().filter(|(i, _)| *i != skip).map(|(_, c)| c).collect::<Vec<_>>();
        let listings: Vec<Vec<Candidate>> = vec![
            vec![],
            vec![nvidia(Vulkan, "0000:01:00.0", "NVIDIA", 70)],
            // a laptop with two GPUs, through Vulkan and DirectX 12
            vec![
                intel(Vulkan, "0000:00:02.0", "Intel Corporation", 60),
                nvidia(Vulkan, "0000:01:00.0", "NVIDIA", 70),
                nvidia(Dx12, "0000:01:00.0", "32.0.15.6094", 36),
                intel(Dx12, "0000:00:02.0", "31.0.101.5186", 36),
                gpu("Microsoft Basic Render Driver", Dx12, Cpu, 0x1414, 0x8c, "", "10.0.26100.1", "", 36),
            ],
            // one GPU through two different drivers, the second exposing more: Linux with AMDVLK and RADV
            vec![radeon("0000:03:00.0", "AMD open-source driver", 58), radeon("0000:03:00.0", "radv", 71)],
            // a vendor's driver and Dozen (Vulkan on DirectX 12)
            vec![nvidia(Vulkan, "", "Dozen", 75), nvidia(Vulkan, "0000:01:00.0", "NVIDIA", 70)],
            // two cards of one model, on their own buses
            vec![radeon("0000:03:00.0", "AMD proprietary driver", 60), radeon("0000:04:00.0", "AMD proprietary driver", 68)],
            // OpenGL reports no ids: two adapters cannot be told apart
            vec![gl("ANGLE", 20), gl("ANGLE", 30)],
            vec![gpu("llvmpipe (LLVM 19.1.0, 256 bits)", Vulkan, Cpu, 0x10005, 0, "", "llvmpipe", "", 50)],
            // the laptop above with either version of the driver alone
            without(0),
            without(1),
        ];
        for adapters in &listings {
            for power in POWERS {
                assert_eq!(choose(adapters, power), wgpu_choice(adapters, power), "{power:?} over {adapters:#?}");
            }
        }
        assert_eq!(choose(&[], HighPerformance), None);
    }

    /// An Intel UHD Graphics 630 (Coffee Lake) on driver 25.20.100.6576 as wgpu 30 lists it. A
    /// Vulkan device on it died inside `igvk64.dll` (0xc0000005) as it was created.
    fn uhd_630() -> Vec<Candidate> {
        vec![
            gpu("Intel(R) UHD Graphics 630", Vulkan, IntegratedGpu, INTEL, 0x3e91, "", "Intel Corporation", "Intel driver", 44),
            gpu("Intel(R) UHD Graphics 630", Dx12, IntegratedGpu, INTEL, 0x3e91, "0000:00:02.0", "25.20.100.6576", "", 36),
            gpu("Microsoft Basic Render Driver", Dx12, Cpu, 0x1414, 0x8c, "", "10.0.26100.9711", "", 36),
        ]
    }

    /// [`uhd_630`] with another Intel GPU in its place.
    fn uhd_630_as(name: &str, device: u32) -> Vec<Candidate> {
        uhd_630().into_iter().map(|c| if c.vendor == INTEL { Candidate { name: name.into(), device, ..c } } else { c }).collect()
    }

    #[test]
    fn an_intel_gen9_to_gen11_gpu_draws_through_directx_12() {
        for power in POWERS {
            assert_eq!(wgpu_choice(&uhd_630(), power), Some(0), "wgpu takes Vulkan, which crashed");
            assert_eq!(choose(&uhd_630(), power), Some(1), "{power:?}");
        }
        // other generations of the family: Skylake (#512), Ice Lake (#1425)
        for (name, device) in [("Intel(R) HD Graphics 520", 0x1916), ("Intel(R) Iris(R) Plus Graphics", 0x8a5a)] {
            let adapters = uhd_630_as(name, device);
            assert_eq!(choose(&adapters, HighPerformance), Some(1), "{name}");
        }
        // whatever the order of the entries
        let mut dx12_first = uhd_630();
        dx12_first.swap(0, 1);
        assert_eq!(choose(&dx12_first, HighPerformance), Some(0));
        // without a usable DirectX 12 entry (`WGPU_BACKEND=vulkan`, or one that cannot draw to the
        // window), Vulkan is all there is
        let vulkan_only: Vec<Candidate> = uhd_630().into_iter().take(1).collect();
        assert_eq!(choose(&vulkan_only, HighPerformance), Some(0));
        let mut dx12_unusable = uhd_630();
        if let Some(c) = dx12_unusable.get_mut(1) {
            c.usable = false;
        }
        assert_eq!(choose(&dx12_unusable, HighPerformance), Some(0));
        // beside a discrete GPU: high performance keeps it; low power takes the Intel GPU's DirectX 12 entry
        let mut laptop = uhd_630();
        laptop.insert(1, gpu("NVIDIA GeForce MX250", Vulkan, DiscreteGpu, 0x10de, 0x1d13, "0000:01:00.0", "NVIDIA", "", 70));
        assert_eq!(choose(&laptop, HighPerformance), Some(1));
        assert_eq!(choose(&laptop, LowPower), Some(2));
    }

    #[test]
    fn a_named_adapter_wins_over_the_power_preference() {
        let intel = |backend, bus, driver| gpu("Intel(R) UHD Graphics 770", backend, IntegratedGpu, INTEL, 0x4680, bus, driver, "", 60);
        let nvidia = |backend, bus, driver| gpu("NVIDIA GeForce RTX 4070", backend, DiscreteGpu, 0x10de, 0x2786, bus, driver, "", 70);
        let laptop = vec![
            intel(Vulkan, "0000:00:02.0", "Intel Corporation"),
            nvidia(Vulkan, "0000:01:00.0", "NVIDIA"),
            nvidia(Dx12, "0000:01:00.0", "32.0.15.6094"),
            intel(Dx12, "0000:00:02.0", "31.0.101.5186"),
        ];
        // a name beats low power, which would take the Intel GPU
        let named = choose_named(&laptop, LowPower, Some("nvidia")).expect("named adapter");
        assert_eq!(laptop[named].device_type, DiscreteGpu);
        assert!(laptop[named].name.contains("NVIDIA"));
        // part of the name, any case
        let named = choose_named(&laptop, LowPower, Some("GEFORCE RTX")).expect("named adapter");
        assert_eq!(laptop[named].device_type, DiscreteGpu);
        // the named Intel GPU under high power: its first entry, as wgpu orders its own entries
        let named = choose_named(&laptop, HighPerformance, Some("intel")).expect("named adapter");
        assert_eq!(laptop[named].device_type, IntegratedGpu);
        // no match, no name, an empty name: the power preference decides, as without a name
        for power in POWERS {
            assert_eq!(choose_named(&laptop, power, Some("radeon")), choose(&laptop, power), "{power:?}");
            assert_eq!(choose_named(&laptop, power, None), choose(&laptop, power), "{power:?}");
            assert_eq!(choose_named(&laptop, power, Some("")), choose(&laptop, power), "{power:?}");
        }
        // a named adapter that cannot draw to the window is not taken
        let mut unusable_named = laptop.clone();
        for c in &mut unusable_named {
            if c.vendor == 0x10de {
                c.usable = false;
            }
        }
        let fallback = choose_named(&unusable_named, HighPerformance, Some("nvidia")).expect("fallback adapter");
        assert!(unusable_named[fallback].usable);
        assert_eq!(unusable_named[fallback].device_type, IntegratedGpu);
    }

    #[test]
    fn automatic_selection_skips_software_adapters_but_a_name_can_ask_for_one() {
        let mut adapters = vec![
            gpu("llvmpipe (LLVM 19.1.0, 256 bits)", Vulkan, Cpu, 0x10005, 0, "", "llvmpipe", "", 50),
            gpu("NVIDIA GeForce RTX 4070", Vulkan, DiscreteGpu, 0x10de, 0x2786, "0000:01:00.0", "NVIDIA", "", 70),
        ];
        for power in POWERS {
            assert_eq!(choose_named(&adapters, power, None).map(|i| adapters[i].device_type), Some(DiscreteGpu), "{power:?}");
            assert_eq!(choose_named(&adapters, power, Some("radeon")).map(|i| adapters[i].device_type), Some(DiscreteGpu), "{power:?}");
        }
        // naming the software adapter is a deliberate request for it
        let asked = choose_named(&adapters, HighPerformance, Some("llvmpipe")).expect("asked software adapter");
        assert_eq!(adapters[asked].device_type, Cpu);
        // with only the software adapter there, automatic selection still draws with it
        adapters.remove(1);
        assert_eq!(choose_named(&adapters, HighPerformance, None), Some(0));
    }

    #[test]
    fn later_intel_gpus_keep_wgpus_choice() {
        for (name, device) in [("Intel(R) Iris(R) Xe Graphics", 0x9a49), ("Intel(R) UHD Graphics 770", 0x4680), ("Intel(R) Arc(TM) Graphics", 0x7d55)] {
            let adapters = uhd_630_as(name, device);
            for power in POWERS {
                assert_eq!(choose(&adapters, power), Some(0), "{name} {power:?}");
            }
        }
        // a discrete Intel GPU of an affected id would not be an integrated one
        let discrete: Vec<Candidate> = uhd_630().into_iter().map(|c| if c.vendor == INTEL { Candidate { device_type: DiscreteGpu, ..c } } else { c }).collect();
        assert_eq!(choose(&discrete, HighPerformance), Some(0));
    }

    #[test]
    fn gen9_to_gen11_ids() {
        // one id of each family: Skylake, Broxton (twice: one shares Haswell's prefix), Gemini Lake,
        // Kaby Lake, Amber Lake, Coffee Lake, Whiskey Lake, Comet Lake, Cannon Lake, Ice Lake,
        // Elkhart Lake, Jasper Lake
        for id in [0x1916, 0x0a84, 0x5a85, 0x3184, 0x5917, 0x87c0, 0x3e91, 0x3ea0, 0x9b41, 0x5a52, 0x8a5a, 0x4571, 0x4e61] {
            assert!(intel_gen9_to_gen11(id), "{id:#06x}");
        }
        // Haswell, Broadwell, Tiger Lake, Rocket Lake, Alder Lake, Raptor Lake, DG1, Arc (DG2),
        // Meteor Lake, Lunar Lake, Battlemage, Panther Lake
        for id in [0x0a16, 0x0a1e, 0x1616, 0x9a49, 0x4c8a, 0x4680, 0x46a6, 0xa780, 0x4905, 0x56a0, 0x7d55, 0x64a0, 0xe20b, 0xb080] {
            assert!(!intel_gen9_to_gen11(id), "{id:#06x}");
        }
    }

    #[test]
    fn two_entries_are_one_gpu_only_with_the_same_ids_type_driver_and_bus() {
        let stale = g513qy().swap_remove(0);
        let newer = g513qy().swap_remove(1);
        assert!(same_gpu_and_driver(&stale, &newer) && same_gpu_and_driver(&stale, &stale));
        // a bus id only one version reports does not tell them apart; two different ones do
        let on_bus = |bus: &str| Candidate { pci_bus_id: bus.into(), ..newer.clone() };
        assert!(same_gpu_and_driver(&stale, &on_bus("0000:03:00.0")));
        assert!(same_gpu_and_driver(&on_bus("0000:03:00.0"), &on_bus("0000:03:00.0")));
        assert!(!same_gpu_and_driver(&on_bus("0000:03:00.0"), &on_bus("0000:04:00.0")));
        for other in [
            Candidate { backend: Dx12, ..newer.clone() },
            Candidate { device_type: IntegratedGpu, ..newer.clone() },
            Candidate { vendor: 0x10de, ..newer.clone() },
            Candidate { device: RADEON_IGPU, ..newer.clone() },
            Candidate { driver: "radv".into(), ..newer.clone() },
        ] {
            assert!(!same_gpu_and_driver(&stale, &other), "{other}");
        }
        let unidentified = Candidate { vendor: 0, device: 0, ..newer };
        assert!(!same_gpu_and_driver(&unidentified, &unidentified));
    }

    #[test]
    fn adapters_that_cannot_draw_to_the_window_are_left_out() {
        let unusable = |which: &dyn Fn(usize, &Candidate) -> bool| {
            let mut adapters = g513qy();
            for (i, c) in adapters.iter_mut().enumerate() {
                c.usable = !which(i, c);
            }
            adapters
        };
        // the newer version cannot: the other entry is all there is of that GPU through Vulkan
        assert_eq!(choose(&unusable(&|i, _| i == 1), HighPerformance), Some(0));
        assert_eq!(choose(&unusable(&|i, _| i == 0), HighPerformance), Some(1));
        // Vulkan cannot at all: DirectX 12
        assert_eq!(choose(&unusable(&|_, c| c.backend == Vulkan), HighPerformance), Some(3));
        assert_eq!(choose(&unusable(&|_, _| true), HighPerformance), None);
    }

    #[test]
    fn candidates_describe_themselves_for_the_log() {
        let adapters = g513qy();
        let text = adapters.get(1).map(ToString::to_string).unwrap_or_default();
        assert_eq!(text, "\"AMD Radeon RX 6800M\" (Vulkan, discrete GPU, driver AMD proprietary driver 26.9.2 (AMD proprietary shader compiler), 68 features)");
        let offscreen = adapters.get(4).map(|c| Candidate { usable: false, ..c.clone() }.to_string()).unwrap_or_default();
        assert_eq!(
            offscreen,
            "\"AMD Radeon(TM) Graphics\" (Dx12, integrated GPU, driver 30.0.13002.13003, 36 features, bus 0000:08:00.0, cannot draw to the window)"
        );
    }

    /// The off-screen instance reads wgpu's flag variables, as the window's does, and keeps its
    /// own backends whatever `WGPU_BACKEND` says (#4084). Run in a child process, which has them set.
    #[test]
    fn native_descriptor_reads_wgpu_flags_but_keeps_its_backends() {
        const CHILD: &str = "FILMCRAFT_TEST_NATIVE_DESCRIPTOR_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "adapter::tests::native_descriptor_reads_wgpu_flags_but_keeps_its_backends", "--nocapture"])
                .env(CHILD, "1")
                .env("WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER", "1")
                .env("WGPU_BACKEND", "gl")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let desc = native_descriptor();
        assert!(desc.flags.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER), "{:?}", desc.flags);
        let backends = if cfg!(windows) { wgpu::Backends::PRIMARY } else { wgpu::Backends::PRIMARY | wgpu::Backends::GL };
        assert_eq!(desc.backends, backends);
    }

    /// Against the adapters of the machine running the tests: `wgpu_choice` is what wgpu's
    /// `request_adapter` returns, and [`pick`] returns that adapter too, a version of it exposing
    /// more features, or for an Intel Gen 9 to Gen 11 GPU its DirectX 12 entry.
    #[test]
    fn on_this_host_the_choice_is_wgpus_unless_its_driver_is_listed_twice() {
        if wgpu::Instance::enabled_backend_features().is_empty() {
            return;
        }
        // no OpenGL: the app leaves it out on Windows, where creating it can crash a driver
        let backends = wgpu::Backends::PRIMARY;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let candidates: Vec<Candidate> = adapters.iter().map(|a| Candidate::of(a, None)).collect();
        for power in POWERS {
            let options = wgpu::RequestAdapterOptions { power_preference: power, ..Default::default() };
            let wgpu_own = pollster::block_on(instance.request_adapter(&options)).ok().map(|a| Candidate::of(&a, None));
            assert_eq!(wgpu_choice(&candidates, power).and_then(|i| candidates.get(i)), wgpu_own.as_ref(), "{power:?} over {candidates:#?}");
            let picked = pick(&adapters, None, power).ok().map(|a| Candidate::of(&a, None));
            match (&wgpu_own, &picked) {
                (Some(wgpu_own), Some(picked)) if wgpu_own != picked => {
                    let newer_version = same_gpu_and_driver(wgpu_own, picked) && picked.features > wgpu_own.features;
                    let intel_dx12 =
                        wgpu_own.vendor == INTEL && intel_gen9_to_gen11(wgpu_own.device) && picked.backend == Backend::Dx12 && picked.device == wgpu_own.device;
                    // with no preference wgpu takes the first listed adapter, software included;
                    // automatic selection takes usable hardware instead
                    let hardware_for_cpu = wgpu_own.device_type == Cpu && picked.device_type != Cpu;
                    assert!(newer_version || intel_dx12 || hardware_for_cpu, "{power:?}: {picked} instead of {wgpu_own}");
                }
                _ => assert_eq!(picked, wgpu_own, "{power:?}"),
            }
        }
        // naming the adapter pick chose returns an adapter with that name (the subset keeps the
        // original adapters), and an unmatched name falls back to the same choice
        if let Ok(chosen) = pick(&adapters, None, HighPerformance) {
            let name = chosen.get_info().name;
            let named = pick_named(&adapters, None, LowPower, Some(&name)).expect("named adapter on this host");
            assert!(named.get_info().name.contains(&name), "{name}");
            let fallback = pick_named(&adapters, None, HighPerformance, Some("no such graphics adapter anywhere")).expect("fallback adapter on this host");
            assert_eq!(Candidate::of(&fallback, None), Candidate::of(&chosen, None));
        }
    }
}
