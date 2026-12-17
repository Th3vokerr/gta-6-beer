//! `BEER_FLIP=<SWITCH>:<seconds>` (a test aid; off when unset): one switch
//! turns from its own value to the other one and back every `<seconds>`
//! inside one run, so a single run compares both states in the same scene
//! at the same GPU clock. Two separate runs rarely match on either.
//!
//! Most switches are read once into a `OnceLock` and cannot change in a
//! run: their code sets up threads, pools or caches by the value. Only the
//! switches listed in [`Switch`] can flip. Each is asked at every use, and
//! either value is safe at any moment:
//!
//! - `BEER_VIEW_PASS_CATCHUP`: each list that reads buffer views by index
//!   catches up the views written since the frame's pass, or does not
//!   (`crate::viewpass`);
//! - `BEER_FRAME_SPIN`: the frame wait's tail spins, or yields the core
//!   (`crate::frame`);
//! - `BEER_UPLOAD_ARENA_AHEAD`: a texture upload arena running low has its
//!   next one made in the background, or when it is needed
//!   (`crate::texevents`).
//!
//! The phases count from the first presented frame: phase 0 is the switch's
//! own value (as set, or its default), phase 1 the other one, and so on.
//! Every change is logged with the time since the first frame, and with
//! `BEER_METRICS` each row's `flip` column holds the phase (0 or 1), so
//! `tools/metrics-report.py` splits the run into the two states.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The switches that can flip inside a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Switch {
    ViewPassCatchup,
    FrameSpin,
    UploadArenaAhead,
}

impl Switch {
    const ALL: [Switch; 3] = [Switch::ViewPassCatchup, Switch::FrameSpin, Switch::UploadArenaAhead];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Switch::ViewPassCatchup => "BEER_VIEW_PASS_CATCHUP",
            Switch::FrameSpin => "BEER_FRAME_SPIN",
            Switch::UploadArenaAhead => "BEER_UPLOAD_ARENA_AHEAD",
        }
    }
}

struct Flip {
    switch: Switch,
    every: Duration,
}

/// `BEER_FLIP`'s value: the switch (named with or without `BEER_`, in any
/// case) and the seconds between changes (at least 1). An error says why
/// not.
fn parse(value: &str) -> Result<(Switch, Duration), String> {
    let (name, seconds) = value.trim().rsplit_once(':').ok_or("expected <SWITCH>:<seconds>")?;
    let name = name.trim().to_ascii_uppercase();
    let name = if name.starts_with("BEER_") { name } else { format!("BEER_{name}") };
    let switch = Switch::ALL.into_iter().find(|s| s.name() == name).ok_or_else(|| {
        let names: Vec<_> = Switch::ALL.iter().map(|s| s.name()).collect();
        format!("{name} cannot flip inside a run; these can: {}", names.join(", "))
    })?;
    let seconds: f64 = seconds.trim().parse().map_err(|_| format!("{seconds:?} is not a number of seconds"))?;
    if !(1.0..=86_400.0).contains(&seconds) {
        return Err(format!("{seconds} s is outside 1 to 86400"));
    }
    Ok((switch, Duration::from_secs_f64(seconds)))
}

fn flip() -> Option<&'static Flip> {
    static FLIP: OnceLock<Option<Flip>> = OnceLock::new();
    FLIP.get_or_init(|| {
        let value = std::env::var("BEER_FLIP").ok().filter(|v| !v.trim().is_empty())?;
        match parse(&value) {
            Ok((switch, every)) => {
                tracing::info!(
                    switch = switch.name(),
                    seconds = every.as_secs_f64(),
                    "flip (BEER_FLIP): the switch turns to its other value and back at this interval, from the first frame"
                );
                Some(Flip { switch, every })
            }
            Err(why) => {
                tracing::warn!(value = %value, "flip (BEER_FLIP): {why}; off");
                None
            }
        }
    })
    .as_ref()
}

/// Whether the flipping switch is in its other phase now.
static FLIPPED: AtomicBool = AtomicBool::new(false);
/// The phase number now (0 until the first frame).
static PHASE: AtomicU64 = AtomicU64::new(0);

/// Whether `switch` is to read the other of its values now: XOR it into the
/// switch's own value at every use.
#[inline]
pub(crate) fn flipped(switch: Switch) -> bool {
    FLIPPED.load(Relaxed) && flip().is_some_and(|f| f.switch == switch)
}

/// The phase `elapsed` falls in, changing every `every`.
fn phase_at(elapsed: Duration, every: Duration) -> u64 {
    (elapsed.as_secs_f64() / every.as_secs_f64()) as u64
}

/// A frame was presented: moves the phase on when its time is up, and logs
/// each change. The phase for the metrics row's `flip` column (0 own value,
/// 1 the other), none without `BEER_FLIP`.
pub(crate) fn tick() -> Option<u8> {
    let f = flip()?;
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    let elapsed = start.elapsed();
    let phase = phase_at(elapsed, f.every);
    if PHASE.swap(phase, Relaxed) != phase {
        let other = phase % 2 == 1;
        FLIPPED.store(other, Relaxed);
        tracing::info!(
            switch = f.switch.name(),
            phase,
            t_s = format_args!("{:.3}", elapsed.as_secs_f64()),
            metrics_t_s = ?crate::metrics::now_s().map(|t| format!("{t:.3}")),
            "flip (BEER_FLIP): {} now at {}",
            f.switch.name(),
            if other { "the other value" } else { "its own value" }
        );
    }
    Some(u8::from(phase % 2 == 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_names_a_switch_that_can_flip_and_an_interval() {
        assert_eq!(parse("BEER_FRAME_SPIN:30"), Ok((Switch::FrameSpin, Duration::from_secs(30))));
        assert_eq!(parse(" view_pass_catchup : 2.5 "), Ok((Switch::ViewPassCatchup, Duration::from_millis(2500))));
        assert_eq!(parse("UPLOAD_ARENA_AHEAD:60"), Ok((Switch::UploadArenaAhead, Duration::from_secs(60))));
        assert!(parse("BEER_ASYNC_COMPUTE:30").is_err(), "read once: cannot flip");
        assert!(parse("BEER_FRAME_SPIN").is_err());
        assert!(parse("BEER_FRAME_SPIN:abc").is_err());
        assert!(parse("BEER_FRAME_SPIN:0.5").is_err(), "under a second");
    }

    #[test]
    fn phases_change_at_each_interval() {
        let every = Duration::from_secs(30);
        assert_eq!(phase_at(Duration::ZERO, every), 0);
        assert_eq!(phase_at(Duration::from_secs(29), every), 0);
        assert_eq!(phase_at(Duration::from_secs(30), every), 1);
        assert_eq!(phase_at(Duration::from_secs(61), every), 2);
    }

    #[test]
    fn nothing_flips_without_the_switch() {
        // The test process has no BEER_FLIP: every switch reads its own value.
        if std::env::var_os("BEER_FLIP").is_none() {
            for s in Switch::ALL {
                assert!(!flipped(s));
            }
            assert_eq!(tick(), None);
        }
    }
}
