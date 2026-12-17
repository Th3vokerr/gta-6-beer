//! The release under memory pressure (with `BEER_PIPELINE_BY_PLACE=1`;
//! `BEER_PIPELINE_BY_PLACE_PRESSURE`: on under pressure unless `0`,
//! `always` releases whether or not memory is short, for testing): host
//! pipelines unused for [`IDLE_SECS`] or more are given back when the PC
//! runs short of memory, so a long session's private bytes stop climbing.
//!
//! The out-of-range release (`super::release_pass`) already gives back what
//! is idle and 300 m (on foot) / 400 m (in a vehicle) away. What it keeps
//! for good: pipelines whose cells are nearer, and those the list of places
//! does not know (nothing would make them ahead again). Under pressure this
//! release also takes those, when unused for five minutes or more and with
//! no cell within [`KEEP_FOOT_M`] / [`KEEP_CAR_M`] (past the far ring, so
//! they are made ahead again before the player gets there). Never released:
//! the general pipelines, compute pipelines, those whose loss would last,
//! quad mask variants (`super::super::release`).
//!
//! One released this way and asked for again is made again from its blob
//! with the draw waiting for it (`super::super::ready`) rather than
//! skipped: a graphics pipeline's blob load is fractions of a millisecond
//! to a few, where a skipped draw shows. The wait is held to the frame's
//! budget for such waits (`wait_back` there): a driver that compiles one
//! again can take seconds. The first such asks are logged and
//! all are counted, with the time waited.
//!
//! Memory pressure, looked at every [`EVERY_SECS`] s:
//!
//! - the commit at [`COMMIT_ON_PCT`]% of its limit or more, or
//! - the private bytes at [`PRIVATE_ON_PCT`]% of the PC's RAM or more.
//!
//! Over until both are [`OFF_BELOW`] points under their marks. A 64 GB PC
//! after 20 minutes of driving was seen at commit 71%, private 25 GB of
//! 63 GB (40%): not short. A 32 GB PC with the same 25 GB private: 78%:
//! short.
//!
//! In batches of at most [`BATCH`] every [`EVERY_SECS`] s, oldest first, on
//! the by-place thread (at the lowest priority), through the release's
//! grave (dropped 300 frames later, past any draw that holds one).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Unused this long before a release under pressure.
const IDLE_SECS: f64 = 300.0;
/// Kept while one of its cells is this near (past the far ring: 100 m on
/// foot, 150 m in a vehicle).
pub(super) const KEEP_FOOT_M: f32 = 150.0;
pub(super) const KEEP_CAR_M: f32 = 250.0;
// Past the far ring (made ahead again before the player is there) and
// within the out-of-range release's keep (300 m / 400 m).
const _: () = assert!(
    KEEP_FOOT_M > 100.0 && KEEP_CAR_M > 150.0 && KEEP_FOOT_M <= super::RELEASE_FOOT_M && KEEP_CAR_M <= super::RELEASE_CAR_M
);
/// Most released per pass, and the passes' spacing.
pub(super) const BATCH: usize = 256;
const EVERY_SECS: u64 = 30;
/// Pressure marks, percent: the commit of its limit, the private bytes of the RAM.
const COMMIT_ON_PCT: u64 = 85;
const PRIVATE_ON_PCT: u64 = 70;
/// Points under both marks at which the pressure is over.
const OFF_BELOW: u64 = 5;
/// What one host pipeline holds in the driver, about (a blob's mean size,
/// 134 KB). For the log's estimate only.
const EST_KB: u64 = 134;
/// Re-asks logged one by one, the first of a run.
const LOGGED_ASKS: u64 = 20;
/// The frame samples kept: those older than the idle time and two minutes
/// more are let go, and never more than this many.
const SAMPLES_CAP: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Off,
    Pressure,
    Always,
}

/// `BEER_PIPELINE_BY_PLACE_PRESSURE`: unset (or anything else) on under
/// pressure, `0`/`off` off, `always`.
pub(super) fn parse_mode(v: Option<&str>) -> Mode {
    match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false") => Mode::Off,
        Some("always") => Mode::Always,
        _ => Mode::Pressure,
    }
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = parse_mode(std::env::var("BEER_PIPELINE_BY_PLACE_PRESSURE").ok().as_deref());
        tracing::info!(
            mode = ?m,
            idle_s = IDLE_SECS,
            commit_pct = COMMIT_ON_PCT,
            private_of_ram_pct = PRIVATE_ON_PCT,
            "pipelines by place: host pipelines unused 5 minutes and away are released under memory pressure \
             (BEER_PIPELINE_BY_PLACE_PRESSURE: 0 off, always for testing)"
        );
        m
    })
}

/// Why memory is short, if it is: `was` whether it was at the last look
/// (over until both figures are [`OFF_BELOW`] points under their marks).
pub(super) fn short_of_memory(was: bool, private: u64, commit: u64, limit: u64, ram: u64) -> Option<&'static str> {
    let pct = |part: u64, whole: u64| part.saturating_mul(100).checked_div(whole).unwrap_or(0);
    let less = if was { OFF_BELOW } else { 0 };
    if limit > 0 && pct(commit, limit) >= COMMIT_ON_PCT - less {
        Some("commit")
    } else if ram > 0 && pct(private, ram) >= PRIVATE_ON_PCT - less {
        Some("private bytes")
    } else {
        None
    }
}

/// The frame of the last sample `idle_s` or more before `now_s` (samples:
/// seconds, frame, oldest first): a pipeline last used in it or before has
/// been unused that long.
pub(super) fn frame_before(samples: &VecDeque<(f64, u64)>, now_s: f64, idle_s: f64) -> Option<u64> {
    samples.iter().rev().find(|(t, _)| *t <= now_s - idle_s).map(|(_, f)| *f)
}

/// Adds the sample (`now_s`, `frame`) and lets go of those no cutoff needs.
fn sample(samples: &mut VecDeque<(f64, u64)>, now_s: f64, frame: u64) {
    samples.push_back((now_s, frame));
    while samples.front().is_some_and(|(t, _)| *t < now_s - IDLE_SECS - 120.0) || samples.len() > SAMPLES_CAP {
        samples.pop_front();
    }
}

static SHORT: AtomicBool = AtomicBool::new(false);
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Asked for again: made by then, made after a wait, still not made after it.
static BACK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The asks' waits: total and longest, µs.
static WAITED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

struct State {
    t0: Instant,
    samples: VecDeque<(f64, u64)>,
    last_pass: Option<Instant>,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// A look from the by-place thread: the frame cutoff of five idle minutes
/// and why memory is short, when a pass is due and it is.
pub(super) fn due() -> Option<(u64, &'static str)> {
    let m = mode();
    if m == Mode::Off {
        return None;
    }
    let now = Instant::now();
    let cutoff = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let st = st.get_or_insert_with(|| State { t0: now, samples: VecDeque::new(), last_pass: None });
        let now_s = now.duration_since(st.t0).as_secs_f64();
        sample(&mut st.samples, now_s, crate::frame::current());
        if st.last_pass.is_some_and(|at| now.duration_since(at) < Duration::from_secs(EVERY_SECS)) {
            return None;
        }
        st.last_pass = Some(now);
        frame_before(&st.samples, now_s, IDLE_SECS)
    };
    let why = match m {
        Mode::Always => Some("always (BEER_PIPELINE_BY_PLACE_PRESSURE=always)"),
        _ => pressure(),
    };
    // Nothing to make one again from without the blobs on disk.
    crate::pipeline::blobs::dir()?;
    Some((cutoff?, why?))
}

/// The PC's memory now, and whether it is short.
fn pressure() -> Option<&'static str> {
    let status = super::super::memory_status()?;
    let private = crate::cardmem::process_memory().map_or(0, |(_, private)| private);
    let limit = status.ull_total_page_file;
    let commit = limit.saturating_sub(status.ull_avail_page_file);
    let ram = status.ull_total_phys;
    let was = SHORT.load(Relaxed);
    let why = short_of_memory(was, private, commit, limit, ram);
    if why.is_some() != was {
        SHORT.store(why.is_some(), Relaxed);
        let mb = |b: u64| b >> 20;
        tracing::info!(
            short = why.is_some(),
            why = why.unwrap_or("-"),
            private_mb = mb(private),
            commit_mb = mb(commit),
            limit_mb = mb(limit),
            ram_mb = mb(ram),
            "pipelines by place: memory pressure {}",
            if why.is_some() { "began: idle pipelines are released" } else { "over" }
        );
    }
    why
}

/// A pass released `n` (at the player's `p`, for `why`).
pub(super) fn released(n: usize, p: [f32; 3], why: &str) {
    if n == 0 {
        return;
    }
    let n = n as u64;
    let total = RELEASED.fetch_add(n, Relaxed) + n;
    tracing::info!(
        released = n,
        est_mb_freed = n * EST_KB / 1024,
        released_total = total,
        est_mb_freed_total = total * EST_KB / 1024,
        why,
        x = format_args!("{:.0}", p[0]),
        y = format_args!("{:.0}", p[1]),
        "pipelines by place: released host pipelines unused 5+ minutes, away from the player (made again from their \
         blobs when asked)"
    );
}

/// One released under pressure was asked for again, made already (ahead).
pub(super) fn asked_again_made() {
    BACK[0].fetch_add(1, Relaxed);
}

/// An ask waited `waited` for one released under pressure; `made` by its end.
pub(super) fn waited(waited: Duration, made: bool) {
    let n = BACK[if made { 1 } else { 2 }].fetch_add(1, Relaxed) + 1;
    let us = waited.as_micros() as u64;
    WAITED[0].fetch_add(us, Relaxed);
    WAITED[1].fetch_max(us, Relaxed);
    let all = BACK[1].load(Relaxed) + BACK[2].load(Relaxed);
    if all <= LOGGED_ASKS || !made {
        tracing::info!(
            made,
            waited_ms = format_args!("{:.2}", us as f64 / 1e3),
            asked_again_waited = n,
            "pipelines by place: asked again after a release under pressure (made again from its blob; {})",
            if made { "the draw waited, not skipped" } else { "still not made: the draw was dropped" }
        );
    }
}

/// For the report: released, asked again (made already, after a wait,
/// dropped), waited ms total and longest.
pub(super) fn counts() -> (u64, [u64; 3], f64, f64) {
    (
        RELEASED.load(Relaxed),
        BACK.each_ref().map(|b| b.load(Relaxed)),
        WAITED[0].load(Relaxed) as f64 / 1e3,
        WAITED[1].load(Relaxed) as f64 / 1e3,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_switch_is_on_under_pressure_unless_off_or_always() {
        assert_eq!(parse_mode(None), Mode::Pressure);
        assert_eq!(parse_mode(Some("1")), Mode::Pressure);
        assert_eq!(parse_mode(Some("")), Mode::Pressure);
        assert_eq!(parse_mode(Some(" 0 ")), Mode::Off);
        assert_eq!(parse_mode(Some("off")), Mode::Off);
        assert_eq!(parse_mode(Some("ALWAYS")), Mode::Always);
    }

    #[test]
    fn a_64gb_pc_is_not_short_a_32gb_pc_is() {
        // 20 minutes in: private 25 GB, commit 45 of 63 GB, 63 GB of RAM.
        assert_eq!(short_of_memory(false, 25 * GB, 45 * GB, 63 * GB, 63 * GB), None);
        // The same private bytes on a 32 GB PC with a system-managed page file.
        assert_eq!(short_of_memory(false, 25 * GB, 40 * GB, 64 * GB, 32 * GB), Some("private bytes"));
        // Commit near its limit, whatever the private bytes.
        assert_eq!(short_of_memory(false, 10 * GB, 55 * GB, 64 * GB, 64 * GB), Some("commit"));
        // No figures: not short.
        assert_eq!(short_of_memory(false, 0, 0, 0, 0), None);
    }

    #[test]
    fn pressure_ends_only_well_under_the_marks() {
        // Commit 82%: not short from calm, still short once short.
        assert_eq!(short_of_memory(false, 0, 82, 100, 0), None);
        assert_eq!(short_of_memory(true, 0, 82, 100, 0), Some("commit"));
        assert_eq!(short_of_memory(true, 0, 79, 100, 0), None);
        // Private 67% of RAM the same way.
        assert_eq!(short_of_memory(false, 67, 0, 0, 100), None);
        assert_eq!(short_of_memory(true, 67, 0, 0, 100), Some("private bytes"));
        assert_eq!(short_of_memory(true, 64, 0, 0, 100), None);
    }

    #[test]
    fn nothing_with_a_cell_within_the_keep_radius_is_released() {
        let p = [-2351.5, -5530.0, 6.0];
        // The cell whose middle is about `d` m east of the player.
        let cell = |d: f32| super::super::cell_of([p[0] + d, p[1], p[2]]);
        assert!(super::super::within(&[cell(120.0)], p, KEEP_FOOT_M));
        assert!(!super::super::within(&[cell(190.0)], p, KEEP_FOOT_M));
        assert!(super::super::within(&[cell(190.0)], p, KEEP_CAR_M), "in a vehicle: 250 m");
        assert!(super::super::within(&[cell(500.0), cell(10.0)], p, KEEP_FOOT_M), "any cell near keeps it");
    }

    #[test]
    fn idle_is_measured_in_seconds_through_the_frames_seen() {
        let samples: VecDeque<(f64, u64)> = [(0.0, 100), (100.0, 6100), (200.0, 12100), (305.0, 18400)].into();
        assert_eq!(frame_before(&samples, 250.0, 300.0), None, "not five minutes of looks yet");
        assert_eq!(frame_before(&samples, 300.0, 300.0), Some(100));
        assert_eq!(frame_before(&samples, 450.0, 300.0), Some(6100), "the newest look five minutes back");
        assert_eq!(frame_before(&samples, 600.0, 300.0), Some(12100), "the look at 305 s is under five minutes old");
        assert_eq!(frame_before(&samples, 605.0, 300.0), Some(18400));
    }

    #[test]
    fn the_samples_stay_bounded() {
        let mut samples = VecDeque::new();
        for i in 0..10_000u64 {
            sample(&mut samples, i as f64 * 5.0, i * 300);
        }
        assert!(samples.len() <= ((IDLE_SECS + 120.0) / 5.0) as usize + 1);
        let mut dense = VecDeque::new();
        for i in 0..10_000u64 {
            sample(&mut dense, i as f64 * 0.001, i);
        }
        assert_eq!(dense.len(), SAMPLES_CAP);
    }
}
