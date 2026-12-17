//! The title's warm color filter, held neutral on request (`color_filter`
//! in `settings.ini`, F10's first row).
//!
//! Every frame the title works out its timecycle: the weather's and the
//! place's values, mixed into one array of floats, with its modifiers run
//! over it. Partway through, one function of the title's takes the array's
//! color temperature (target and tint) for the picture. `apps/beer`
//! (`hooks::color_filter`) runs something of ours right before that
//! function; while the filter is asked off it writes the two values as 0,
//! and the picture has no warm yellow-green tint (the title eases to it
//! over a moment when it eases its own). Asked on, nothing is written, and
//! the title's next update puts its own values back.
//!
//! The values are found by name, in the table that pairs each name's hash
//! with its place in the array, the first time the filter is off. While it
//! is on (the default), the hook costs one load of [`held`] a frame.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// The hashes (`joaat`) of the two values' names, as the title's name
/// table holds them: `color_temperature_target` and
/// `color_temperature_tint`. 0 is neutral for both.
pub const NAMES: [u32; 2] = [0x9130_F059, 0x9C27_E2F7];

/// The most entries a name table of the title's is taken to have; a bigger
/// count is not a table.
pub const MOST_NAMES: usize = 8192;

/// The filter is asked off: the values are held neutral. On (the game's
/// own look) is its default (`ScreenEffect::kept_by_default`), also before
/// the settings are read.
static HELD: AtomicBool = AtomicBool::new(false);

/// Held by the tests that change [`HELD`] or the hook's state, which are
/// the whole process's.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const NOT_HOOKED: u8 = 0;
const HOOKED: u8 = 1;
const MISSING: u8 = 2;

/// How the hook stands: not placed, placed, or placed with the values not
/// found in the title's table.
static HOOK: AtomicU8 = AtomicU8::new(NOT_HOOKED);

/// The menu's or the file's choice: `kept` is the title's own look.
pub fn set_color_filter(kept: bool) {
    HELD.store(!kept, Ordering::Relaxed);
}

/// Whether the values are to be held neutral now (the hook's one load).
pub fn held() -> bool {
    HELD.load(Ordering::Relaxed)
}

/// The hook before the title takes its color temperature is placed (or not).
pub fn mark_hooked(placed: bool) {
    HOOK.store(if placed { HOOKED } else { NOT_HOOKED }, Ordering::Release);
}

/// The title's table has no such values (or none that fits): nothing is
/// written from here on.
pub fn mark_missing() {
    HOOK.store(MISSING, Ordering::Release);
}

/// Whether the values can be held: the hook is placed and they were not
/// found missing.
pub fn usable() -> bool {
    HOOK.load(Ordering::Acquire) == HOOKED
}

/// The menu's line for the row: empty while it works.
pub fn status() -> String {
    match HOOK.load(Ordering::Acquire) {
        NOT_HOOKED => "Not active: no hook for this game build.".into(),
        MISSING => "Not active: the game has no such values.".into(),
        _ => String::new(),
    }
}

/// The places in the array of the two [`NAMES`], from the title's table
/// (hash, place pairs), each below `cells` (the floats the array can
/// have); `None` when either is missing or out of the array.
pub fn places(table: impl IntoIterator<Item = (u32, u32)>, cells: u32) -> Option<[u32; 2]> {
    let mut found = [None; 2];
    for (hash, place) in table {
        for (n, name) in NAMES.iter().enumerate() {
            if hash == *name && found[n].is_none() {
                found[n] = Some(place);
            }
        }
    }
    let [Some(a), Some(b)] = found else { return None };
    (a < cells && b < cells).then_some([a, b])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_actions::joaat;

    #[test]
    fn the_names_are_the_color_temperature_values() {
        assert_eq!(NAMES, [joaat("color_temperature_target"), joaat("color_temperature_tint")]);
    }

    #[test]
    fn both_values_are_found_by_name_and_kept_inside_the_array() {
        let table = [(0x1111_1111, 0), (NAMES[1], 7), (0x2222_2222, 8), (NAMES[0], 3)];
        assert_eq!(places(table, 1407), Some([3, 7]));
        // A name twice: the first place counts.
        assert_eq!(places([(NAMES[0], 3), (NAMES[1], 7), (NAMES[0], 9)], 1407), Some([3, 7]));
        // One missing, or a place past the array: nothing.
        assert_eq!(places([(NAMES[0], 3)], 1407), None);
        assert_eq!(places([(NAMES[0], 3), (NAMES[1], 1407)], 1407), None);
        assert_eq!(places(std::iter::empty(), 1407), None);
    }

    #[test]
    fn the_filter_is_held_only_when_asked_off_and_says_when_it_cannot_be() {
        let _one = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            HELD.load(Ordering::Relaxed),
            !beer_game::settings::ScreenEffect::ColorFilter.kept_by_default(),
            "the start matches the setting's default"
        );
        set_color_filter(true);
        assert!(!held());
        set_color_filter(false);
        assert!(held());
        set_color_filter(true);
        assert!(!held());

        mark_hooked(false);
        assert!(!usable());
        assert_eq!(status(), "Not active: no hook for this game build.");
        mark_hooked(true);
        assert!(usable());
        assert_eq!(status(), "");
        mark_missing();
        assert!(!usable());
        assert_eq!(status(), "Not active: the game has no such values.");
        mark_hooked(false);
    }
}
