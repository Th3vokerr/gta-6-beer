//! What the host graphics card is and the rules that follow from it, chosen
//! once when the device is made ([`init`]). Radeon support is experimental:
//! the rules below are the ones Radeon players needed elsewhere, and they
//! switch on for AMD cards only, so an NVIDIA card runs exactly as before.
//!
//! - The compiler guard: a crash inside AMD's shader compiler (`amdxc64.dll`)
//!   while a pipeline is made becomes a refused pipeline instead of a crash
//!   of the game (`pipeline::guard`). `BEER_COMPILER_GUARD=0` turns it off.
//! - The breakable-glass prepass: its pipeline can hang or crash the compiler
//!   on RX 6000 and RX 9000 cards, so its draws are left out there (the glass
//!   still draws, without its prepass). `BEER_AMD_GLASS_PREPASS=1` makes it
//!   anyway, `0` leaves it out on RX 7000 too.
//! - At most 8 pipeline workers: each one holds a share of the driver's
//!   compiler memory.
//! - The view heaps keep their portable size (1,000,000 views): the larger
//!   one is known to crash the compiler on some ray-tracing programs.
//!   `BEER_UNCAPPED_VIEWS=1` probes the larger size as on other cards.
//!
//! Under Wine or Proton (Linux, experimental) on an NVIDIA card, where the
//! NVIDIA kernel driver ran out of GPU mappings and ended the run:
//!
//! - Whole buffers instead of sparse (reserved) ones for ray tracing's
//!   structures and streamed geometry. `BEER_WINE_NO_SPARSE=0` keeps sparse
//!   ones; `1` asks for whole ones on any card.
//! - The title's streaming budget at most 3000 MB on a card of any size
//!   (`crate::pager`), unless the launch asks for one.
//!
//! Before [`init`] (offline translation, early probes) the rules are those
//! of an unknown card, which are NVIDIA's.

use std::sync::OnceLock;

pub(crate) const AMD: u32 = 0x1002;
pub(crate) const NVIDIA: u32 = 0x10de;
const INTEL: u32 = 0x8086;

/// The card's maker, by its PCI vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other(u32),
}

impl From<u32> for Vendor {
    fn from(id: u32) -> Self {
        match id {
            NVIDIA => Self::Nvidia,
            AMD => Self::Amd,
            INTEL => Self::Intel,
            other => Self::Other(other),
        }
    }
}

/// An AMD card's generation, by its PCI device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    /// RX 6000 (Navi 21 to 24).
    Rdna2,
    /// RX 7000 (Navi 31 to 33), the devices reported to make the glass prepass.
    Rdna3,
    /// RX 9000 (Navi 44 and 48).
    Rdna4,
    Other,
}

impl Family {
    fn of(vendor: Vendor, device: u32) -> Self {
        if vendor != Vendor::Amd {
            return Self::Other;
        }
        match device {
            0x744C | 0x747E | 0x73F0 | 0x7480 | 0x7483 | 0x7499 | 0x749F => Self::Rdna3,
            0x7550..=0x759F => Self::Rdna4,
            0x73A0..=0x73EF | 0x73F1..=0x73FF | 0x7420..=0x743F => Self::Rdna2,
            _ => Self::Other,
        }
    }
}

/// The breakable-glass prepass's shader (a pixel shader of the title).
const GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// The rules for the host card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Policy {
    pub vendor: Vendor,
    pub device: u32,
    pub family: Family,
    pub wine: bool,
    /// Catch faults of AMD's shader compiler while a pipeline is made.
    pub compiler_guard: bool,
    /// Leave out the draws of the breakable-glass prepass.
    pub skip_glass: bool,
    /// The most pipeline workers, where the card asks for fewer.
    pub worker_cap: Option<usize>,
    /// Whether the view heaps may be made larger than the portable size.
    pub probe_large_heap: bool,
    /// Whole buffers where sparse ones would be made (`crate::sparse`).
    pub whole_buffers: bool,
    /// Cap the title's streaming budget (`crate::pager`).
    pub limit_pager_budget: bool,
}

impl Policy {
    fn detect(vendor: Vendor, device: u32, wine: bool, read: impl Fn(&str) -> Option<String>) -> Self {
        let amd = vendor == Vendor::Amd;
        let nvidia_wine = vendor == Vendor::Nvidia && wine;
        let family = Family::of(vendor, device);
        let setting = |key: &str| read(key).map(|v| v.trim().to_ascii_lowercase());
        let off = |v: &str| matches!(v, "0" | "off" | "false" | "no");
        let on = |v: &str| matches!(v, "1" | "on" | "true" | "yes");
        let glass_made = match setting("BEER_AMD_GLASS_PREPASS").as_deref() {
            Some(v) if on(v) => true,
            Some(v) if off(v) => false,
            _ => family == Family::Rdna3,
        };
        Self {
            vendor,
            device,
            family,
            wine,
            compiler_guard: cfg!(all(windows, target_env = "msvc", target_arch = "x86_64"))
                && amd
                && !wine
                && !setting("BEER_COMPILER_GUARD").as_deref().is_some_and(off),
            skip_glass: amd && !glass_made,
            worker_cap: amd.then_some(8),
            probe_large_heap: !wine && (!amd || setting("BEER_UNCAPPED_VIEWS").as_deref().is_some_and(on)),
            whole_buffers: setting("BEER_WINE_NO_SPARSE").map_or(nvidia_wine, |v| !off(v.as_str())),
            limit_pager_budget: nvidia_wine,
        }
    }

    /// Whether the draws of shader `hash` are left out on this card.
    pub(crate) fn skips(&self, hash: &str) -> bool {
        self.skip_glass && hash.eq_ignore_ascii_case(GLASS_PREPASS)
    }
}

static HOST: OnceLock<Policy> = OnceLock::new();

/// The rules of an unknown card, before [`init`]: NVIDIA's, never Wine's.
fn unselected() -> &'static Policy {
    static UNSELECTED: OnceLock<Policy> = OnceLock::new();
    UNSELECTED.get_or_init(|| Policy::detect(Vendor::Other(0), 0, false, |_| None))
}

/// The host card's rules.
pub(crate) fn policy() -> &'static Policy {
    HOST.get().unwrap_or_else(unselected)
}

/// Chooses the rules for the card the device was made on: once, right after
/// the device and before any pipeline worker or view heap.
pub(crate) fn init(vendor_id: u32, device: u32, name: &str) -> &'static Policy {
    HOST.get_or_init(|| {
        let policy = Policy::detect(Vendor::from(vendor_id), device, crate::host::on_wine(), |key| std::env::var(key).ok());
        let mut rules = Vec::new();
        for (on, rule) in [
            (policy.compiler_guard, "compiler guard"),
            (policy.skip_glass, "glass prepass left out"),
            (policy.worker_cap.is_some(), "8 pipeline workers at most"),
            (!policy.probe_large_heap, "portable view heaps"),
            (policy.whole_buffers, "whole buffers instead of sparse"),
            (policy.limit_pager_budget, "streaming budget at most 3000 MB"),
        ] {
            if on {
                rules.push(rule);
            }
        }
        if policy.vendor == Vendor::Amd {
            tracing::info!(
                card = name, device = format_args!("{device:#06x}"), family = ?policy.family, wine = policy.wine,
                rules = %rules.join(", "),
                "host device: Radeon (experimental), its rules"
            );
        } else {
            tracing::info!(
                card = name, vendor = format_args!("{vendor_id:#06x}"), device = format_args!("{device:#06x}"),
                wine = policy.wine, rules = %rules.join(", "), "host device: card"
            );
        }
        policy
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(vendor: u32, device: u32, wine: bool) -> Policy {
        Policy::detect(Vendor::from(vendor), device, wine, |_| None)
    }

    #[test]
    fn an_nvidia_card_and_an_unknown_one_get_no_radeon_rule() {
        for policy in [rules(NVIDIA, 0x2783, false), rules(0, 0, false), unselected().clone()] {
            assert!(!policy.compiler_guard);
            assert!(!policy.skip_glass);
            assert_eq!(policy.worker_cap, None);
            assert!(policy.probe_large_heap);
            assert!(!policy.skips(GLASS_PREPASS));
            assert!(!policy.whole_buffers && !policy.limit_pager_budget);
        }
    }

    #[test]
    fn radeon_families_follow_their_devices() {
        assert_eq!(rules(AMD, 0x73DF, false).family, Family::Rdna2);
        assert_eq!(rules(AMD, 0x744C, false).family, Family::Rdna3);
        assert_eq!(rules(AMD, 0x73F0, false).family, Family::Rdna3, "RX 7600M XT inside Navi 2x numbers");
        assert_eq!(rules(AMD, 0x7550, false).family, Family::Rdna4);
        assert_eq!(rules(AMD, 0x1681, false).family, Family::Other);
        assert_eq!(rules(NVIDIA, 0x7550, false).family, Family::Other);
    }

    #[test]
    fn the_glass_prepass_is_made_on_rx_7000_only_unless_asked() {
        assert!(rules(AMD, 0x73DF, false).skips("CAD3ECFDCDCF2A7D"));
        assert!(!rules(AMD, 0x744C, false).skips(GLASS_PREPASS));
        assert!(rules(AMD, 0x7550, false).skips(GLASS_PREPASS));
        assert!(!rules(AMD, 0x7550, false).skips("cad3ecfdcdcf2a7e"));
        let asked = |value: &'static str| {
            Policy::detect(Vendor::Amd, 0x7550, false, move |k| (k == "BEER_AMD_GLASS_PREPASS").then(|| value.into()))
        };
        assert!(!asked("1").skips(GLASS_PREPASS));
        assert!(asked("maybe").skips(GLASS_PREPASS));
        let rdna3_off = Policy::detect(Vendor::Amd, 0x744C, false, |k| (k == "BEER_AMD_GLASS_PREPASS").then(|| "0".into()));
        assert!(rdna3_off.skips(GLASS_PREPASS));
    }

    #[test]
    fn radeon_gets_its_rules_and_wine_no_guard_or_large_heap() {
        let native = rules(AMD, 0x744C, false);
        assert_eq!(native.compiler_guard, cfg!(all(windows, target_env = "msvc", target_arch = "x86_64")));
        assert_eq!(native.worker_cap, Some(8));
        assert!(!native.probe_large_heap);
        let wine = rules(AMD, 0x744C, true);
        assert!(!wine.compiler_guard);
        assert!(!wine.probe_large_heap);
        assert!(!rules(NVIDIA, 0x2783, true).probe_large_heap);
        let guard_off = Policy::detect(Vendor::Amd, 0x744C, false, |k| (k == "BEER_COMPILER_GUARD").then(|| " Off ".into()));
        assert!(!guard_off.compiler_guard);
        assert!(!wine.whole_buffers && !wine.limit_pager_budget, "Radeon under Wine keeps sparse buffers");
        let uncapped = Policy::detect(Vendor::Amd, 0x744C, false, |k| (k == "BEER_UNCAPPED_VIEWS").then(|| "1".into()));
        assert!(uncapped.probe_large_heap);
    }

    #[test]
    fn nvidia_under_wine_gets_whole_buffers_and_a_streaming_cap() {
        let wine = rules(NVIDIA, 0x2783, true);
        assert!(wine.whole_buffers && wine.limit_pager_budget);
        assert!(!wine.compiler_guard && wine.worker_cap.is_none());
        let native = rules(NVIDIA, 0x2783, false);
        assert!(!native.whole_buffers && !native.limit_pager_budget);
        let sparse = Policy::detect(Vendor::Nvidia, 0x2783, true, |k| (k == "BEER_WINE_NO_SPARSE").then(|| "0".into()));
        assert!(!sparse.whole_buffers && sparse.limit_pager_budget);
        let asked = Policy::detect(Vendor::Nvidia, 0x2783, false, |k| (k == "BEER_WINE_NO_SPARSE").then(|| "1".into()));
        assert!(asked.whole_buffers);
    }
}
