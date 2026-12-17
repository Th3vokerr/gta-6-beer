//! Half-size host copies of the title's interface targets
//! (`BEER_UI_HALF=1`, off by default).
//!
//! The title draws its interface into 3840x2160 targets whatever the output,
//! as the console does: some 420 MB of card memory for targets shown at
//! 1080p on a 6 GB card. Asked for, and on a card whose alias pool shares
//! memory (`crate::cardmem::share_pool`: a small card), a host copy of such a
//! target is made 1920x1080 ([`wanted_now`]) and marked ([`halved`]); the
//! draws into it have their viewports and scissors halved
//! (`crate::draw` `State::targets_viewed`). The interface plane is sampled
//! by its coordinates when it is composed, so a smaller one shows the same,
//! at 1080p. Meant for 1080p screens: on a larger output the interface is
//! drawn at 1080p and stretched.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{D3D12_VIEWPORT, ID3D12Resource};
use windows::core::GUID;

pub(crate) const FULL: (u64, u32) = (3840, 2160);
pub(crate) const HALF: (u64, u32) = (1920, 1080);
/// `DXGI_FORMAT_R8G8B8A8_UNORM`.
const FORMAT: u32 = 28;
/// The flags of the title's description: a target that shaders write, no
/// depth.
const TARGET_UNORDERED: u32 = 5;
const MARK: GUID = GUID::from_u128(0x5d2c_8a71_3e46_4b09_a1f7_c03b_96e4_2d58);

/// Any host copy was halved (the mark is read only then).
static ANY: AtomicBool = AtomicBool::new(false);

fn toggle(raw: Option<&str>) -> bool {
    matches!(raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("1" | "true" | "on" | "yes"))
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = toggle(std::env::var("BEER_UI_HALF").ok().as_deref());
        if on {
            tracing::info!("interface targets: half-size host copies allowed on a card sharing its alias pool (BEER_UI_HALF)");
        }
        on
    })
}

/// Whether a host copy of this description is made half size: a 4K target
/// that shaders write, of one level, not placed in title memory (`at` 0),
/// on a card that `shares` its alias pool.
pub(crate) fn wanted(width: u64, height: u32, format: u32, flags: u32, mips: u16, at: usize, shares: bool) -> bool {
    at == 0 && (width, height) == FULL && format == FORMAT && flags & 7 == TARGET_UNORDERED && mips == 1 && shares
}

/// [`wanted`], with the switch and the card's sharing as they are now.
pub(crate) fn wanted_now(width: u64, height: u32, format: u32, flags: u32, mips: u16, at: usize) -> bool {
    (width, height) == FULL
        && enabled()
        && wanted(width, height, format, flags, mips, at, crate::cardmem::share_pool())
}

/// Marks a host copy made at [`HALF`].
pub(crate) fn halved(texture: &ID3D12Resource) {
    let mark = 1u8;
    // SAFETY: a live resource; the data is one byte of ours.
    if let Err(e) = unsafe { texture.SetPrivateData(&MARK, 1, Some((&raw const mark).cast())) } {
        tracing::warn!(error = %e, "interface targets: a half-size host copy takes no mark; its draws are not rescaled");
        return;
    }
    ANY.store(true, Ordering::Release);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("interface targets: host copies made 1920x1080 (4K on the console; BEER_UI_HALF=1)"));
}

/// Whether `texture` is a host copy made at [`HALF`].
pub(crate) fn is_halved(texture: &ID3D12Resource) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let (mut mark, mut size) = (0u8, 1u32);
    // SAFETY: a live resource; the out pointers are ours, of one byte.
    let asked = unsafe { texture.GetPrivateData(&MARK, &mut size, Some((&raw mut mark).cast())) };
    asked.is_ok() && size == 1 && mark == 1
}

/// Whether draws into targets of which `halved` are half size and `plain`
/// are not have their viewports and scissors halved: only with every target
/// halved (with both, the draws keep their scale, said once).
pub(crate) fn rescales([plain, halved]: [usize; 2]) -> bool {
    if halved > 0 && plain > 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(halved, plain, "interface targets: a half-size copy bound beside a full-size target; its draws keep their scale (said once)")
        });
        return false;
    }
    halved > 0
}

pub(crate) fn viewport(v: &D3D12_VIEWPORT) -> D3D12_VIEWPORT {
    D3D12_VIEWPORT { TopLeftX: v.TopLeftX * 0.5, TopLeftY: v.TopLeftY * 0.5, Width: v.Width * 0.5, Height: v.Height * 0.5, ..*v }
}

/// `[lo, hi)` halved outward, so no pixel the full rectangle covered is cut.
fn halve(lo: i32, hi: i32) -> (i32, i32) {
    let low = lo.div_euclid(2);
    if hi <= lo {
        return (low, low);
    }
    (low, (i64::from(hi) + 1).div_euclid(2) as i32)
}

pub(crate) fn scissor(r: &RECT) -> RECT {
    let (left, right) = halve(r.left, r.right);
    let (top, bottom) = halve(r.top, r.bottom);
    RECT { left, top, right, bottom }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui(at: usize, shares: bool) -> bool {
        wanted(3840, 2160, 28, 5, 1, at, shares)
    }

    #[test]
    fn only_unplaced_4k_interface_targets_on_a_sharing_card_are_halved() {
        assert!(ui(0, true));
        assert!(!ui(0, false));
        assert!(!ui(0x1518000000, true));
        assert!(!wanted(2560, 1440, 28, 5, 1, 0, true));
        assert!(!wanted(3840, 2160, 10, 5, 1, 0, true));
        assert!(!wanted(3840, 2160, 28, 3, 1, 0, true));
        assert!(!wanted(3840, 2160, 28, 5, 2, 0, true));
    }

    #[test]
    fn halved_rectangles_cover_what_the_full_ones_did() {
        assert_eq!(scissor(&RECT { left: 0, top: 0, right: 3840, bottom: 2160 }), RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        assert_eq!(scissor(&RECT { left: 3, top: 5, right: 7, bottom: 9 }), RECT { left: 1, top: 2, right: 4, bottom: 5 });
        assert_eq!(scissor(&RECT { left: 4, top: 4, right: 4, bottom: 4 }), RECT { left: 2, top: 2, right: 2, bottom: 2 });
        let v = viewport(&D3D12_VIEWPORT { TopLeftX: 100.0, TopLeftY: 50.0, Width: 3840.0, Height: 2160.0, MinDepth: 0.0, MaxDepth: 1.0 });
        assert_eq!((v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MaxDepth), (50.0, 25.0, 1920.0, 1080.0, 1.0));
    }

    #[test]
    fn mixed_targets_keep_their_scale() {
        assert!(rescales([0, 1]));
        assert!(!rescales([1, 1]));
        assert!(!rescales([1, 0]));
    }
}
