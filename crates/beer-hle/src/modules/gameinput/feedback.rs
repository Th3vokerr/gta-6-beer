//! The game's Vibration & Haptics Strength slider scales the game's own
//! effects, but at 0 the game still sends motor levels, trigger effects
//! and pad haptics audio. At 0 we mute all three; at any other position
//! the game's levels pass through untouched.
use std::sync::atomic::{AtomicBool, Ordering};

use super::{haptics, playstation};

/// The slider is at 0.
static MUTED: AtomicBool = AtomicBool::new(false);
/// The rumble thread still has to send the pads one stop after a mute,
/// even when the game sends no further motor levels.
static STOP_PENDING: AtomicBool = AtomicBool::new(false);

/// The slider is at 0: no rumble, trigger effects or haptics audio.
pub(super) fn muted() -> bool {
    MUTED.load(Ordering::Acquire)
}

/// Takes the one stop owed to the pads since the last mute.
pub(super) fn take_stop() -> bool {
    STOP_PENDING.swap(false, Ordering::AcqRel)
}

/// The mute state for slider position `strength` (0..=10), `None` when the
/// value is not a slider position and changes nothing.
fn muted_at(strength: u32) -> Option<bool> {
    (strength <= 10).then_some(strength == 0)
}

/// Called with the slider's value each time the game applies its
/// settings. Only a change is acted on and logged.
pub(crate) fn set_feedback_strength(strength: u32) {
    let Some(mute) = muted_at(strength) else {
        return;
    };
    if MUTED.swap(mute, Ordering::AcqRel) == mute {
        return;
    }
    if mute {
        STOP_PENDING.store(true, Ordering::Release);
        playstation::clear_triggers();
        haptics::clear_pending();
    }
    tracing::info!(strength, muted = mute, "controller feedback: game's vibration strength applied");
}

/// The motor levels to send: the game's, or none while muted.
pub(super) fn gate(low: u16, high: u16) -> (u16, u16) {
    if muted() { (0, 0) } else { (low, high) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_zero_mutes_and_other_values_change_nothing() {
        assert_eq!(muted_at(0), Some(true));
        for strength in 1..=10 {
            assert_eq!(muted_at(strength), Some(false));
        }
        assert_eq!(muted_at(11), None);
        assert_eq!(muted_at(u32::MAX), None);
    }
}
