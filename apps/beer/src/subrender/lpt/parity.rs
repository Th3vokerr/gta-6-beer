//! The lighting parity file's roles (`BEER_LIGHTING_PARITY`, diagnostics
//! builds; `beer_gpu::parity`): each part's recording thread is given its
//! role and first marker before the exec call, and the title's marker
//! function is detoured so each bind carries the last marker passed.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::split::Part;

/// The title's lighting marker function `(context, marker id)`, and its end.
const MARKER: usize = 0x0036_9A50;
const MARKER_END: usize = 0x0036_9A79;
/// The marker function's moved start.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Whether the parity file is asked for (and the hook placed or not).
pub(super) fn on() -> bool {
    beer_gpu::parity::init()
}

/// The role and first marker of `part` in the parity file, with the
/// lighting split `ways` ways this frame (0: not split) and `phase` (1 or
/// 11) noted; `None`: not noted.
pub(super) fn role(part: Part, ways: u8, phase: u32) -> Option<(u8, u8)> {
    match (phase, part) {
        (1, Part::Lighting) => Some((1, 0x3e)),
        (1, Part::LightingA2) => Some((2, 0x46)),
        (1, Part::LightingB) => Some(if ways == 4 { (3, 0x49) } else { (2, 0x49) }),
        (1, Part::LightingC) => Some(if ways == 4 { (4, 0x49) } else { (3, 0x49) }),
        (11, Part::Scene) => Some((1, 0x58)),
        (11, Part::SceneB) => Some((2, 0x6d)),
        _ => None,
    }
}

/// A part's thread starts (before the exec call).
pub(super) fn begin(part: Part) {
    if !beer_gpu::parity::active() {
        return;
    }
    if let Some((role, marker)) = role(part, super::split::lighting_ways(), beer_gpu::parity::phase()) {
        beer_gpu::parity::set_role(role, marker);
    }
}

/// The part's thread is done (after the exec call).
pub(super) fn end() {
    beer_gpu::parity::set_role(0, 0);
}

extern "system" fn marker(context: usize, id: u32) -> u64 {
    beer_gpu::parity::set_marker(id as u8);
    // SAFETY: the moved start the detour stored before it was placed.
    let original: extern "system" fn(usize, u32) -> u64 =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    original(context, id)
}

/// Detours the marker function (when the file is asked for).
///
/// # Safety
/// `base` is the mapped image and no title code runs yet.
pub(super) unsafe fn install(base: usize) {
    // SAFETY: the caller's; the function's bytes are decoded first.
    match unsafe { beer_loader::detour_found(base + MARKER, base + MARKER_END, marker as *const () as usize, &ORIGINAL) } {
        Ok(()) => tracing::info!(phase = beer_gpu::parity::phase(), "lighting parity: marker hook placed"),
        Err(e) => tracing::warn!("lighting parity: marker hook not placed: {e}; binds carry their part's first marker"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_follow_the_split() {
        assert_eq!(role(Part::Lighting, 4, 1), Some((1, 0x3e)));
        assert_eq!(role(Part::LightingA2, 4, 1), Some((2, 0x46)));
        assert_eq!(role(Part::LightingB, 4, 1), Some((3, 0x49)));
        assert_eq!(role(Part::LightingC, 4, 1), Some((4, 0x49)));
        assert_eq!(role(Part::LightingB, 3, 1), Some((2, 0x49)));
        assert_eq!(role(Part::LightingC, 3, 1), Some((3, 0x49)));
        assert_eq!(role(Part::Lighting, 0, 1), Some((1, 0x3e)), "unsplit: the whole phase");
        assert_eq!(role(Part::Scene, 0, 1), None);
        assert_eq!(role(Part::Lighting, 4, 11), None);
        assert_eq!(role(Part::Scene, 0, 11), Some((1, 0x58)));
        assert_eq!(role(Part::SceneB, 0, 11), Some((2, 0x6d)));
        assert_eq!(role(Part::None, 4, 1), None);
    }
}
