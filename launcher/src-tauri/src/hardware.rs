use serde::Serialize;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    pub gpu: Option<String>,
    /// The card's PCI vendor (0x10de NVIDIA, 0x1002 AMD, 0x8086 Intel) and device, 0 when unknown.
    pub(crate) gpu_vendor: u32,
    pub(crate) gpu_device: u32,
    pub(crate) vram_bytes: Option<usize>,
    /// Whether the video memory is the test size of `BEER_TEST_VRAM_GB`, not the card's.
    pub(crate) vram_test: bool,
    pub(crate) logical_cores: usize,
    /// The processor's name, as it reports it (`AMD Ryzen 7 7800X3D 8-Core Processor`).
    pub(crate) cpu: Option<String>,
    /// The threads of the processor's fastest cores (the performance cores of a hybrid
    /// Intel processor; every thread elsewhere), when Windows says.
    pub(crate) fast_threads: Option<usize>,
    pub(crate) ram_bytes: Option<u64>,
    /// The primary monitor's current mode, width and height in pixels.
    pub(crate) monitor: Option<(u32, u32)>,
    os: String,
}

impl Hardware {
    #[cfg(test)]
    pub(crate) fn for_test(gpu: &str, vram_bytes: usize, logical_cores: usize, ram_bytes: u64, monitor: (u32, u32)) -> Self {
        let upper = gpu.to_ascii_uppercase();
        let gpu_vendor = if upper.contains("RADEON") {
            0x1002
        } else if upper.contains("ARC") || upper.contains("INTEL") {
            0x8086
        } else {
            0x10de
        };
        Self {
            gpu: Some(gpu.into()),
            gpu_vendor,
            gpu_device: 0,
            vram_bytes: Some(vram_bytes),
            vram_test: false,
            logical_cores,
            cpu: None,
            fast_threads: None,
            ram_bytes: Some(ram_bytes),
            monitor: Some(monitor),
            os: "Windows".into(),
        }
    }
}

/// The video memory size to test with instead of the card's (`BEER_TEST_VRAM_GB=6` or `8`):
/// onboarding then picks for a card of that size, and Play limits the game to such a card's
/// budget ([`test_card_budget_mb`]). For trying the 6 and 8 GB rows on a larger card.
pub(crate) fn test_vram_gb() -> Option<u32> {
    std::env::var("BEER_TEST_VRAM_GB").ok()?.trim().parse::<u32>().ok().filter(|gb| (2..=24).contains(gb))
}

/// The game's video memory budget for the test size, in MB: what Windows gives a game on a
/// card of that size with the desktop on it (about 88%).
pub(crate) fn test_card_budget_mb() -> Option<u64> {
    test_vram_gb().map(|gb| u64::from(gb) * 1024 * 88 / 100)
}

/// The streaming target for the test size, in MB: what a real card of that size gets by
/// itself (`beer_gpu::pager`: a third of the card's budget under 10 GB), which the engine
/// cannot see from the card it really runs on.
pub(crate) fn test_stream_budget_mb() -> Option<u64> {
    test_vram_gb().filter(|gb| *gb < 10).and(test_card_budget_mb()).map(|mb| mb / 3)
}

/// The hardware with the test video memory size put in, when one is set.
fn with_test_vram(mut hardware: Hardware) -> Hardware {
    if let Some(gb) = test_vram_gb() {
        hardware.vram_bytes = Some((gb as usize) << 30);
        hardware.vram_test = true;
    }
    hardware
}

/// The processor's name from CPUID (its brand string), on x86-64.
fn cpu_name() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        // CPUID is on every x86-64 processor (a safe call in this toolchain); the brand
        // leaves exist when the highest extended leaf reaches 0x80000004.
        let max = std::arch::x86_64::__cpuid(0x8000_0000).eax;
        if max < 0x8000_0004 {
            return None;
        }
        let mut bytes = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            let r = std::arch::x86_64::__cpuid(leaf);
            for word in [r.eax, r.ebx, r.ecx, r.edx] {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
        }
        let name = String::from_utf8_lossy(&bytes).trim_matches(char::from(0)).split_whitespace().collect::<Vec<_>>().join(" ");
        (!name.is_empty()).then_some(name)
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// The threads of the cores of the highest efficiency class (Windows numbers a hybrid
/// processor's performance cores above its efficiency cores; a uniform one has one class).
#[cfg(windows)]
fn fast_threads() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut len = 0u32;
    // SAFETY: a null buffer asks for the size only.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds `len` bytes, 8-byte aligned.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buffer.as_mut_ptr().cast()), &mut len) }.ok()?;
    let base = buffer.as_ptr().cast::<u8>();
    let mut cores = Vec::new();
    let mut offset = 0usize;
    while offset + size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= len as usize {
        // SAFETY: Windows wrote whole records of `Size` bytes, one after another.
        let info = unsafe { &*base.add(offset).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() };
        if info.Size == 0 {
            break;
        }
        // SAFETY: records of RelationProcessorCore hold a PROCESSOR_RELATIONSHIP.
        let core = unsafe { &info.Anonymous.Processor };
        let masks = unsafe { std::slice::from_raw_parts(core.GroupMask.as_ptr(), usize::from(core.GroupCount.max(1))) };
        let threads: u32 = masks.iter().map(|g| g.Mask.count_ones()).sum();
        cores.push((core.EfficiencyClass, threads as usize));
        offset += info.Size as usize;
    }
    let best = cores.iter().map(|&(class, _)| class).max()?;
    Some(cores.iter().filter(|&&(class, _)| class == best).map(|&(_, threads)| threads).sum())
}

/// Whether an adapter is a graphics card to describe: not a software one, and
/// not a virtual display (remote desktop, streaming or headless displays have
/// no video memory). NVIDIA, AMD and Intel adapters always count, since some
/// integrated ones report no dedicated memory.
#[cfg_attr(not(windows), allow(dead_code))]
fn real_adapter(software: bool, dedicated_vram: usize, vendor: u32) -> bool {
    !software && (dedicated_vram > 0 || matches!(vendor, 0x10de | 0x1002 | 0x8086))
}

#[cfg(windows)]
pub fn detect() -> Hardware {
    use windows::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::{
            Graphics::{
                Dxgi::{
                    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
                },
                Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW},
            },
            System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW},
        },
        core::Interface,
    };

    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // DXGI fills the adapter descriptor and ntdll fills the sized version structure.
    let adapter = unsafe {
        CreateDXGIFactory1::<IDXGIFactory1>()
            .ok()
            .and_then(|factory| {
                let preferred = factory.cast::<IDXGIFactory6>().ok();
                (0..)
                    .map_while(|index| {
                        preferred
                            .as_ref()
                            .map_or_else(
                                || factory.EnumAdapters1(index),
                                |factory| {
                                    factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                                        index,
                                        DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                    )
                                },
                            )
                            .ok()
                    })
                    .filter_map(|adapter| adapter.GetDesc1().ok())
                    .find(|desc| {
                        real_adapter(
                            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
                            desc.DedicatedVideoMemory,
                            desc.VendorId,
                        )
                    })
            })
    };
    let os = if unsafe { RtlGetVersion(&mut version) }.is_ok() {
        let name = if version.dwBuildNumber >= 22000 {
            "Windows 11"
        } else {
            "Windows"
        };
        format!(
            "{name} · {}.{}.{}",
            version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
        )
    } else {
        "Windows".into()
    };
    let mut memory = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is sized above; Windows fills it.
    let ram_bytes = unsafe { GlobalMemoryStatusEx(&mut memory) }.is_ok().then_some(memory.ullTotalPhys);
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: no device name means the primary display; the mode is sized above.
    let monitor = unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) }
        .as_bool()
        .then_some((mode.dmPelsWidth, mode.dmPelsHeight))
        .filter(|&(w, h)| w > 0 && h > 0);
    with_test_vram(Hardware {
        gpu_vendor: adapter.as_ref().map_or(0, |desc| desc.VendorId),
        gpu_device: adapter.as_ref().map_or(0, |desc| desc.DeviceId),
        vram_test: false,
        cpu: cpu_name(),
        fast_threads: fast_threads(),
        gpu: adapter.as_ref().map(|desc| {
            String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_owned()
        }),
        vram_bytes: adapter.map(|desc| desc.DedicatedVideoMemory),
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        ram_bytes,
        monitor,
        os,
    })
}

/// On Linux: the graphics card from the kernel's list (`/sys/class/drm`),
/// its name and memory from `nvidia-smi` on NVIDIA, and the memory of the
/// PC from `/proc/meminfo`. Read once: `nvidia-smi` takes a moment.
#[cfg(target_os = "linux")]
pub fn detect() -> Hardware {
    static CACHE: std::sync::OnceLock<Hardware> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            use std::{fs, process::{Command, Stdio}, time::{Duration, Instant}};
            let cards = linux_probe::cards(std::path::Path::new("/"));
            let mut smi = String::new();
            if cards.iter().any(|card| card.vendor == 0x10de)
                && let Ok(mut child) = Command::new("nvidia-smi")
                    .args(["--query-gpu=pci.bus_id,name,memory.total", "--format=csv,noheader,nounits"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
            {
                // A driver that does not answer must not hold the launcher up.
                let deadline = Instant::now() + Duration::from_millis(1500);
                while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(15));
                }
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    let _ = child.kill();
                }
                if let Ok(out) = child.wait_with_output()
                    && out.status.success()
                {
                    smi = String::from_utf8_lossy(&out.stdout).into_owned();
                }
            }
            let (gpu, vram_bytes, (gpu_vendor, gpu_device)) = linux_probe::describe(&cards, &linux_probe::nvidia(&smi));
            let os = fs::read_to_string("/etc/os-release")
                .ok()
                .and_then(|text| text.lines().find_map(|line| line.strip_prefix("PRETTY_NAME=")).map(|name| name.trim_matches('"').to_owned()))
                .unwrap_or_else(|| "Linux".into());
            with_test_vram(Hardware {
                gpu,
                gpu_vendor,
                gpu_device,
                vram_bytes,
                vram_test: false,
                logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
                cpu: cpu_name(),
                fast_threads: None,
                ram_bytes: fs::read_to_string("/proc/meminfo").ok().and_then(|text| linux_probe::ram(&text)),
                monitor: None,
                os,
            })
        })
        .clone()
}

/// What the Linux launcher reads of the graphics cards, apart from where it
/// reads it, so the reading is tested on every system.
#[cfg(any(target_os = "linux", test))]
mod linux_probe {
    use std::{fs, path::Path};

    /// A card the kernel lists: its PCI vendor, device and slot, and its
    /// video memory where the driver says (amdgpu).
    pub(super) struct Card {
        pub vendor: u32,
        pub device: u32,
        pub slot: String,
        pub vram: Option<usize>,
    }

    /// The cards under `<root>/sys/class/drm` (`card0`, not its connectors).
    pub(super) fn cards(root: &Path) -> Vec<Card> {
        let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) else { return Vec::new() };
        let mut cards = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let device = entry.path().join("device");
            let Ok(uevent) = fs::read_to_string(device.join("uevent")) else { continue };
            let field = |key: &str| uevent.lines().find_map(|line| line.strip_prefix(key)).map(str::trim);
            let Some((vendor, id)) = field("PCI_ID=").and_then(|pci| pci.split_once(':')) else { continue };
            let (Ok(vendor), Ok(id)) = (u32::from_str_radix(vendor, 16), u32::from_str_radix(id, 16)) else { continue };
            let vram = fs::read_to_string(device.join("mem_info_vram_total"))
                .ok()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .filter(|&bytes| bytes > 0);
            cards.push(Card { vendor, device: id, slot: field("PCI_SLOT_NAME=").unwrap_or_default().to_owned(), vram });
        }
        cards
    }

    /// `nvidia-smi --query-gpu=pci.bus_id,name,memory.total` lines (CSV, no
    /// header, no units): each card's slot, name and memory in bytes.
    pub(super) fn nvidia(text: &str) -> Vec<(String, String, usize)> {
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split(',').map(str::trim);
                let slot = fields.next()?.to_owned();
                let name = fields.next()?.to_owned();
                let mib: usize = fields.next()?.parse().ok()?;
                Some((slot, name, mib.checked_mul(1 << 20)?))
            })
            .collect()
    }

    /// The bus, device and function of a PCI slot: `nvidia-smi` writes the
    /// domain with eight digits, the kernel with four.
    fn bus_device_function(slot: &str) -> String {
        slot.rsplitn(3, ':').take(2).collect::<Vec<_>>().join(":").to_ascii_lowercase()
    }

    /// The card to describe, by its name and video memory: NVIDIA, AMD or
    /// Intel before other vendors, then the one with the most memory; with its PCI vendor and device.
    pub(super) fn describe(cards: &[Card], smi: &[(String, String, usize)]) -> (Option<String>, Option<usize>, (u32, u32)) {
        cards
            .iter()
            .map(|card| {
                let known = matches!(card.vendor, 0x10de | 0x1002 | 0x8086);
                let named = smi
                    .iter()
                    .find(|(slot, ..)| card.vendor == 0x10de && bus_device_function(slot) == bus_device_function(&card.slot));
                let ids = (card.vendor, card.device);
                match named {
                    Some((_, name, bytes)) => (name.clone(), Some(*bytes), known, ids),
                    None => {
                        let vendor = match card.vendor {
                            0x10de => "NVIDIA",
                            0x1002 => "AMD",
                            0x8086 => "Intel",
                            _ => "Other",
                        };
                        (format!("{vendor} graphics (PCI {:04x}:{:04x})", card.vendor, card.device), card.vram, known, ids)
                    }
                }
            })
            .max_by_key(|(_, vram, known, _)| (*known, vram.unwrap_or(0)))
            .map_or((None, None, (0, 0)), |(name, vram, _, ids)| (Some(name), vram, ids))
    }

    /// The PC's memory in bytes, from `/proc/meminfo`.
    pub(super) fn ram(meminfo: &str) -> Option<u64> {
        let kb = meminfo.lines().find_map(|line| line.strip_prefix("MemTotal:"))?.trim().strip_suffix("kB")?.trim();
        kb.parse::<u64>().ok()?.checked_mul(1024)
    }

    #[test]
    fn the_card_with_the_most_memory_is_named_from_nvidia_smi() {
        let temp = tempfile::tempdir().unwrap();
        for (card, uevent, vram) in [
            ("card0", "DRIVER=i915\nPCI_ID=8086:A780\nPCI_SLOT_NAME=0000:00:02.0\n", None),
            ("card1", "DRIVER=nvidia\nPCI_ID=10DE:2684\nPCI_SLOT_NAME=0000:01:00.0\n", None),
            ("card1-DP-1", "PCI_ID=10DE:2684\n", None),
            ("card2", "DRIVER=amdgpu\nPCI_ID=1002:744C\nPCI_SLOT_NAME=0000:03:00.0\n", Some("25753026560\n")),
        ] {
            let device = temp.path().join("sys/class/drm").join(card).join("device");
            fs::create_dir_all(&device).unwrap();
            fs::write(device.join("uevent"), uevent).unwrap();
            if let Some(vram) = vram {
                fs::write(device.join("mem_info_vram_total"), vram).unwrap();
            }
        }
        let cards = cards(temp.path());
        assert_eq!(cards.len(), 3, "connectors are not cards");
        let smi = nvidia("00000000:01:00.0, NVIDIA GeForce RTX 4090, 24564\n");
        let (gpu, vram, ids) = describe(&cards, &smi);
        assert_eq!(gpu.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(ids, (0x10de, 0x2684));
        assert_eq!(vram, Some(24564 << 20));
        // Without nvidia-smi the Radeon's reported memory is the most.
        let (gpu, vram, ids) = describe(&cards, &[]);
        assert_eq!(gpu.as_deref(), Some("AMD graphics (PCI 1002:744c)"));
        assert_eq!(ids, (0x1002, 0x744c));
        assert_eq!(vram, Some(25_753_026_560));
        assert_eq!(describe(&[], &smi), (None, None, (0, 0)));
        assert_eq!(ram("MemTotal:       32768000 kB\nMemFree: 1 kB\n"), Some(32_768_000 * 1024));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn detect() -> Hardware {
    with_test_vram(Hardware {
        gpu: None,
        gpu_vendor: 0,
        gpu_device: 0,
        vram_bytes: None,
        vram_test: false,
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        cpu: cpu_name(),
        fast_threads: None,
        ram_bytes: None,
        monitor: None,
        os: std::env::consts::OS.to_owned(),
    })
}

#[cfg(test)]
mod adapter_tests {
    use super::real_adapter;

    #[test]
    fn virtual_displays_without_video_memory_are_skipped() {
        assert!(real_adapter(false, 8 << 30, 0x10de));
        assert!(real_adapter(false, 0, 0x8086), "integrated Intel graphics");
        assert!(!real_adapter(false, 0, 0x1414), "a virtual display adapter");
        assert!(!real_adapter(false, 0, 0x1ab8), "another virtual display adapter");
        assert!(!real_adapter(true, 1 << 30, 0x1414), "the software adapter");
        assert!(real_adapter(false, 4 << 30, 0x5143), "another vendor with video memory");
    }
}
