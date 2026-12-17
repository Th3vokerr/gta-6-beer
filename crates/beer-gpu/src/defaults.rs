//! The switches this release turns on by default: the set it was measured
//! with in play, against the release before it.
//!
//! Each is set at the start of `beer` only when the environment does not
//! hold it already, so the launcher's choice and a user's own value win, and
//! `BEER_<NAME>=0` (or the switch's own off word) turns one off again. Only
//! `BEER_MIP_BIAS` is in the warm manifest's key ([`crate::pipeline`]
//! `manifest`), since it reaches the samplers; a cache warmed with these
//! defaults serves them unchanged.
//!
//! Left out on purpose: the switches that only log, and those found to hang
//! the card, flicker textures or slow shader building in testing. The
//! half-size interface (`BEER_UI_HALF`) is left out too: it acts on small
//! cards only, and on outputs over 1080p it showed the picture enlarged.

/// The defaults, `(name, value)`.
pub const SWITCHES: &[(&str, &str)] = &[
    // Command lists and submission.
    ("BEER_HEAP_DIRECT", "1"),
    ("BEER_OBJECT_DIRECT", "1"),
    ("BEER_SUBMIT_AHEAD", "1"),
    ("BEER_PRESENT_QUEUE", "1"),
    ("BEER_LIST_LOCKFREE", "1"),
    ("BEER_WORKER_QUANTUM", "1"),
    ("BEER_BACK_LIST", "1"),
    ("BEER_THIN_PRIORITY", "normal-unthrottled"),
    ("BEER_VIEW_PASS_AHEAD", "1"),
    ("BEER_VIEW_PASS_PRIORITY", "above"),
    ("BEER_GUEST_READ_FAST", "1"),
    ("BEER_REPLAY_DIRTY_FAST", "1"),
    ("BEER_HEAP_BITSETS", "1"),
    ("BEER_TITLEVIEWS_INDEX", "1"),
    ("BEER_SUBMIT_ONE_SCAN", "1"),
    ("BEER_DESC_SWEEP_OUTSIDE", "1"),
    ("BEER_KEPT_LIST_SWEEP", "1"),
    // Recording threads.
    ("BEER_SUBRENDER_LPT", "all"),
    ("BEER_LIGHTING_SPLIT", "4"),
    ("BEER_P11_SPLIT", "1"),
    ("BEER_RT_PHASE_BOOST", "1"),
    ("BEER_LIGHTING_BOOST", "1"),
    ("BEER_SUBRENDER_A2_FIRST", "1"),
    ("BEER_SUBRENDER_FAST_POP", "1"),
    // Pipelines.
    ("BEER_PIPELINE_BY_PLACE", "1"),
    ("BEER_MENU_HOLD_CAP", "1"),
    ("BEER_MENU_PREMAKE", "1"),
    ("BEER_PIPELINE_WAIT_BOOST", "1"),
    ("BEER_DRIVER_CACHE_AT_MENU", "1"),
    ("BEER_PREP_AT_CLOSE", "1"),
    // Ray tracing structures and memory.
    ("BEER_RT_GENERATIONS", "1"),
    ("BEER_RT_COMPACT", "1"),
    ("BEER_BVH_SCRATCH", "1"),
    ("BEER_RESIDENCY_KEEP", "1"),
    ("BEER_PAGER_WARM_POOL", "1"),
    ("BEER_PAGER_REFUSAL_YIELD", "1"),
    // Textures and streaming.
    ("BEER_TEXEVENTS_SHARDED", "1"),
    ("BEER_WATCH_PAGEBITS", "1"),
    ("BEER_TEX_EARLY_GUARD", "1"),
    ("BEER_DSTORAGE_INDEX_SHARDS", "1"),
    ("BEER_BATCH_DETILE", "1"),
    ("BEER_TEXPACK_FAST", "1"),
    // Audio and the title's threads.
    ("BEER_XMA_AVX2", "1"),
    ("BEER_XMA_HEAP_SHARED", "1"),
    ("BEER_XMA_ACTIVE_SLOTS", "1"),
    ("BEER_XAPU_LOCKFREE_SLOTS", "1"),
    ("BEER_TLS_ELIDE", "1"),
    ("BEER_TLS_KEEP_INDEX", "1"),
    ("BEER_RT_COLLECTOR_PREFETCH", "1"),
    ("BEER_FAST_SCAN_4D9D9F0", "1"),
    // Frame generation and pacing.
    ("BEER_FG_PACE_EVENT", "1"),
    ("BEER_FG_MIDFRAME", "1"),
    ("BEER_REFLEX_FG_NOSLEEP", "1"),
    ("BEER_FRAME_CAP_SHOWN", "auto"),
    // Picture and input.
    ("BEER_MIP_BIAS", "auto-soft"),
    ("BEER_CONSOLE_RT_DEFAULTS", "1"),
    ("BEER_QUERY_DROPPED_VISIBLE", "1"),
    ("BEER_ANALOG_TRIGGERS", "1"),
];

/// Sets each of [`SWITCHES`] the environment does not hold, and returns how
/// many it set.
///
/// # Safety
/// Writes the process environment: call it first in `main`, before any other
/// thread starts.
pub unsafe fn apply() -> usize {
    let mut set = 0;
    for (name, value) in SWITCHES {
        if std::env::var_os(name).is_none() {
            // SAFETY: the caller's contract, no other thread yet.
            unsafe { std::env::set_var(name, value) };
            set += 1;
        }
    }
    set
}

#[cfg(test)]
mod tests {
    use super::SWITCHES;

    #[test]
    fn each_default_is_given_once() {
        for (n, (name, _)) in SWITCHES.iter().enumerate() {
            assert!(name.starts_with("BEER_"), "{name}");
            assert!(!SWITCHES[n + 1..].iter().any(|(other, _)| other == name), "{name} given twice");
        }
    }

    #[test]
    fn the_switches_found_unsafe_in_testing_stay_off() {
        for name in [
            "BEER_RT_PUBLISH_AFTER_FENCE",
            "BEER_PIPELINE_BY_PLACE_REASK",
            "BEER_RAIN_FIX",
            "BEER_LIGHTING_PROF",
            "BEER_THIN_TRACE_MS",
            "BEER_FRAME_RATE",
            "BEER_UI_HALF",
        ] {
            assert!(!SWITCHES.iter().any(|(n, _)| *n == name), "{name}");
        }
    }
}
