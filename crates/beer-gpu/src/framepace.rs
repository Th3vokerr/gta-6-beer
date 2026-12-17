//! Frame pacing choice (`BEER_FRAME_PACING`, the launcher's Frame pacing row):
//!
//! - `cap` (the default, and any text not below): what the layer always did.
//!   The game's frames are held to the frame-rate cap (`frame_rate`: the
//!   title's own interval and the layer's frame clock, `crate::frame`).
//! - `off`: no frame-rate cap and no smoothing. The title's cap is put at
//!   [`UNCAPPED_FPS`] (`beer_hle::settings`) and the frame clock runs at it
//!   ([`clock_interval`]), so each frame is presented as soon as it is ready.
//! - `smooth`: no frame-rate cap either, and a frame that comes out clearly
//!   quicker than the game's last ones is held a little before its present
//!   ([`hold`]: to 0.92 of the median of the last 31 frames, by at most a
//!   tenth of that median). The median is of the game's own frame times
//!   (the holds taken off), so it comes down within about 16 frames of a
//!   heavy scene and follows the game as it gets faster. Even frames are
//!   never held.
//!
//! Smooth pacing holds the frames the layer presents itself (no frame
//! generation, or Streamline's, which then paces the held frame's pictures);
//! the layer's own frame generation spreads its pictures over the title's
//! measured frame time (`crate::dlssfg`).
//!
//! `BEER_FRAME_CAP_SHOWN=<fps>|auto` (off; the launcher's Shown FPS cap):
//! a cap on the pictures the screen shows a second, 30 to 360, or `auto`,
//! just under the monitor's refresh (`refresh - refresh * refresh / 3600`:
//! 240 Hz 224, 144 Hz 138.24, 120 Hz 116, so a screen of variable refresh
//! stays in its range). With frame generation the game's own frames are held
//! to the cap over the pictures shown for each ([`shown`]). It holds with
//! any frame pacing; with pacing Off or Smooth it is the cap there is.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What `BEER_FRAME_PACING` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pacing {
    /// The game's frames held to the frame-rate cap: the layer as it always was.
    Cap,
    /// No frame-rate cap; a frame clearly quicker than the last ones held a little.
    Smooth,
    /// No frame-rate cap and no smoothing.
    Off,
}

impl Pacing {
    /// `smooth` and `off`; any other text (none, `cap`, a typo) keeps the cap.
    fn of_env(text: Option<&str>) -> Pacing {
        match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("smooth") => Pacing::Smooth,
            Some("off") => Pacing::Off,
            _ => Pacing::Cap,
        }
    }
}

/// The frame pacing asked for, read once.
pub fn pacing() -> Pacing {
    static PACING: OnceLock<Pacing> = OnceLock::new();
    *PACING.get_or_init(|| {
        let pacing = Pacing::of_env(std::env::var("BEER_FRAME_PACING").ok().as_deref());
        match pacing {
            Pacing::Cap => {}
            Pacing::Off => tracing::info!(
                "frame pacing: off, no frame-rate cap and no smoothing (BEER_FRAME_PACING=off; the title's cap put at {UNCAPPED_FPS})"
            ),
            Pacing::Smooth => tracing::info!(
                "frame pacing: smooth, no frame-rate cap; a frame clearly quicker than the last ones is held a little \
                 (BEER_FRAME_PACING=smooth; the title's cap put at {UNCAPPED_FPS})"
            ),
        }
        pacing
    })
}

/// The frame-rate cap the title is given with pacing off or smooth: the
/// highest `frame_rate` takes, so neither its interval nor its game clock's
/// least step holds the game.
pub const UNCAPPED_FPS: u32 = 300;

/// Whether the title's frame-rate cap is left unused (pacing off or smooth).
pub fn uncapped() -> bool {
    pacing() != Pacing::Cap
}

/// The frame clock's interval for one the title (or F10) asked for: as asked
/// with the cap, at most [`UNCAPPED_FPS`]'s without it. The title's own
/// interval table stops at its display mode's refresh, so the cap it is
/// given above 60 alone would not reach the clock.
pub fn clock_interval(asked: Duration) -> Duration {
    interval_for(asked, uncapped())
}

fn interval_for(asked: Duration, uncapped: bool) -> Duration {
    if uncapped { asked.min(Duration::from_micros(1_000_000 / u64::from(UNCAPPED_FPS))) } else { asked }
}

/// Smooth pacing: the frames it looks at, the game's last [`SMOOTH_FRAMES`].
const SMOOTH_FRAMES: usize = 31;
/// Smooth pacing holds nothing before it has this many frames.
const SMOOTH_FIRST: usize = 8;
/// A frame quicker than this part of the median is held, to it.
const SMOOTH_TO: f64 = 0.92;
/// The most a frame is held, as a part of the median.
const SMOOTH_MOST: f64 = 0.10;
/// Frames slower than this (loads, hitches) are left out, microseconds.
const SMOOTH_LOAD_US: u32 = 250_000;

/// How long smooth pacing holds a frame the game made in `own` microseconds
/// (its holds taken off), the median of its last frames being `median`: up
/// to [`SMOOTH_TO`] of the median where the frame is quicker, by at most
/// [`SMOOTH_MOST`] of it; else nothing.
fn smooth_hold(own: u32, median: u32) -> u32 {
    let to = (f64::from(median) * SMOOTH_TO) as u32;
    let most = (f64::from(median) * SMOOTH_MOST) as u32;
    to.saturating_sub(own).min(most)
}

/// Smooth pacing's look at the game's last frames: at most
/// [`SMOOTH_FRAMES`] of them.
struct Smoother {
    /// The game's own time of its last frames, microseconds, oldest first.
    recent: VecDeque<u32>,
}

impl Smoother {
    const fn new() -> Smoother {
        Smoother { recent: VecDeque::new() }
    }

    /// The median of the last frames (`None`: too few yet).
    fn median(&self) -> Option<u32> {
        if self.recent.len() < SMOOTH_FIRST {
            return None;
        }
        let mut sorted: Vec<u32> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        Some(sorted[sorted.len() / 2])
    }

    /// The game made a frame in `own` microseconds: how long to hold its
    /// present ([`smooth_hold`] against the frames before it), microseconds.
    fn frame(&mut self, own: u32) -> u32 {
        let hold = self.median().map_or(0, |median| smooth_hold(own, median));
        if own <= SMOOTH_LOAD_US {
            if self.recent.len() == SMOOTH_FRAMES {
                self.recent.pop_front();
            }
            self.recent.push_back(own);
        }
        hold
    }
}

/// What [`hold`] waited since the game's last frame, microseconds: taken off
/// that frame's time, so smooth pacing follows the game's own frame time and
/// not its own holds (measuring them would ratchet the hold up).
static WAITED_US: AtomicU64 = AtomicU64::new(0);

/// Before the present of one of the game's frames: with smooth pacing, holds
/// it as [`Smoother`] says. Nothing with the cap or with pacing off.
pub(crate) fn hold() {
    if pacing() != Pacing::Smooth {
        return;
    }
    let _zone = beer_tracy::zone!("frame pacing: smooth hold");
    static LAST_GAME: Mutex<Option<Instant>> = Mutex::new(None);
    static SMOOTHER: Mutex<Smoother> = Mutex::new(Smoother::new());
    let now = Instant::now();
    let waited = Duration::from_micros(WAITED_US.swap(0, Relaxed));
    let Some(last) = LAST_GAME.lock().unwrap_or_else(|e| e.into_inner()).replace(now) else { return };
    let own = (now - last).saturating_sub(waited).as_micros().min(u128::from(u32::MAX)) as u32;
    let hold = SMOOTHER.lock().unwrap_or_else(|e| e.into_inner()).frame(own);
    if hold == 0 {
        return;
    }
    let due = now + Duration::from_micros(u64::from(hold));
    // Sleep to 1.5 ms short of the time, then spin: a sleep overshoots by up
    // to that much.
    let coarse = Duration::from_micros(1500);
    if due - now > coarse {
        std::thread::sleep(due - now - coarse);
    }
    while Instant::now() < due {
        std::hint::spin_loop();
    }
    WAITED_US.fetch_add(Instant::now().saturating_duration_since(now).as_micros().min(u128::from(u32::MAX)) as u64, Relaxed);
}

/// What a `BEER_FRAME_CAP_SHOWN` text asks for: `None` off, `Some(None)`
/// auto, else pictures a second; `Err` for a text it does not take.
fn parse_cap(text: &str) -> Result<Option<Option<f64>>, ()> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "off" | "0" | "none" => Ok(None),
        "auto" => Ok(Some(None)),
        n => match n.parse::<f64>() {
            Ok(cap) if (30.0..=360.0).contains(&cap) => Ok(Some(Some(cap))),
            _ => Err(()),
        },
    }
}

/// `refresh - refresh * (refresh / 3600)`.
fn under_refresh(refresh: f64) -> f64 {
    refresh - refresh * (refresh / 3600.0)
}

/// The primary display's refresh, Hz (0: not known).
fn refresh_hz() -> u32 {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: a structure of the size it names; no device name: the primary
    // display's current settings.
    let ok = unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) };
    // (0 and 1 are "the hardware's default".)
    if ok.as_bool() && mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 0 }
}

/// The cap in pictures shown a second (0: none), found once.
fn cap_fps() -> f64 {
    static CAP: OnceLock<f64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let Ok(asked) = std::env::var("BEER_FRAME_CAP_SHOWN") else { return 0.0 };
        match parse_cap(&asked) {
            Ok(None) => 0.0,
            Ok(Some(None)) => match refresh_hz() {
                0 => {
                    tracing::warn!("shown cap: auto, but the monitor's refresh is not known; no cap (BEER_FRAME_CAP_SHOWN)");
                    0.0
                }
                hz => {
                    let cap = under_refresh(f64::from(hz));
                    tracing::info!(
                        refresh_hz = hz,
                        cap = format_args!("{cap:.2}"),
                        "shown cap: auto, just under the monitor's refresh (BEER_FRAME_CAP_SHOWN=auto)"
                    );
                    cap
                }
            },
            Ok(Some(Some(cap))) => {
                tracing::info!(cap, "shown cap: pictures shown a second (BEER_FRAME_CAP_SHOWN)");
                cap
            }
            Err(()) => {
                tracing::warn!(value = asked.trim(), "shown cap: off, auto or 30 to 360 (BEER_FRAME_CAP_SHOWN); no cap");
                0.0
            }
        }
    })
}

/// The pictures the screen shows for each of the game's frames now.
fn shown_each() -> u32 {
    if crate::xefg::presents() {
        crate::xefg::shown_each()
    } else if crate::dlssfg::running().is_some() {
        crate::dlssfg::generated_each() + 1
    } else {
        1
    }
}

/// The least time between the game's frames, microseconds (0: none), for a
/// cap of `cap` pictures a second (0: none) and `shown_each` pictures a frame.
fn cap_interval_us(cap: f64, shown_each: u32) -> u32 {
    if cap <= 0.0 { 0 } else { (1_000_000.0 * f64::from(shown_each.max(1)) / cap).round() as u32 }
}

/// When the present after one due at `next` (none yet) may go, `now`, at
/// steps of `step`: at `next`, or now where that is past by more than a step
/// (a load, a hitch: the steps start again from now). The next one is due a
/// step after it, so the presents come at even steps of the cap.
fn cap_due(next: Option<Instant>, now: Instant, step: Duration) -> Instant {
    match next {
        Some(due) if due + step > now => due,
        _ => now,
    }
}

/// Whether the shown cap is on (`BEER_FRAME_CAP_SHOWN`): one cached read.
#[inline]
pub(crate) fn shown_cap_on() -> bool {
    cap_fps() > 0.0
}

/// Before a present: holds it as the shown cap (`BEER_FRAME_CAP_SHOWN`)
/// asks; nothing without it. `all_pictures`: the present is all of a game
/// frame's pictures (Streamline's or Intel's swap chain with frame
/// generation), else one picture. `wait`: false only for a picture put in
/// on a submitting thread (frame generation's mid-frame pacer), which is
/// counted but never held.
pub(crate) fn shown(all_pictures: bool, wait: bool) {
    let cap = cap_fps();
    if cap <= 0.0 {
        return;
    }
    let each = shown_each();
    let frame = cap_interval_us(cap, each);
    let interval = u64::from(if all_pictures { frame } else { frame / each.max(1) });
    if interval == 0 {
        return;
    }
    let _zone = beer_tracy::zone!("shown cap: wait");
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let step = Duration::from_micros(interval);
    let due = cap_due(*next, now, step);
    if wait && due > now {
        // Sleep to 1.5 ms short of the time (a sleep overshoots by up to
        // that much), then yield.
        let coarse = Duration::from_micros(1500);
        if due - now > coarse {
            std::thread::sleep(due - now - coarse);
        }
        while Instant::now() < due {
            std::thread::yield_now();
        }
    }
    *next = Some(due.max(now) + step);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_cap_texts() {
        assert_eq!(parse_cap("off"), Ok(None));
        assert_eq!(parse_cap(""), Ok(None));
        assert_eq!(parse_cap("0"), Ok(None));
        assert_eq!(parse_cap(" Auto "), Ok(Some(None)));
        assert_eq!(parse_cap("141"), Ok(Some(Some(141.0))));
        assert_eq!(parse_cap("30"), Ok(Some(Some(30.0))));
        assert_eq!(parse_cap("10"), Err(()));
        assert_eq!(parse_cap("400"), Err(()));
        assert_eq!(parse_cap("fast"), Err(()));
    }

    #[test]
    fn auto_is_just_under_the_refresh() {
        assert!((under_refresh(240.0) - 224.0).abs() < 1e-9);
        assert!((under_refresh(144.0) - 138.24).abs() < 1e-9);
        assert!((under_refresh(120.0) - 116.0).abs() < 1e-9);
        assert!((under_refresh(60.0) - 59.0).abs() < 1e-9);
    }

    #[test]
    fn shown_cap_holds_its_interval() {
        assert_eq!(cap_interval_us(60.0, 1), 16_667);
        assert_eq!(cap_interval_us(30.0, 1), 33_333);
        // With frame generation the game's frames over the pictures shown for each.
        assert_eq!(cap_interval_us(60.0, 2), 33_333);
        assert_eq!(cap_interval_us(0.0, 2), 0);
        // A game far quicker than the cap: the presents go at even steps of it.
        let step = Duration::from_micros(16_667);
        let t0 = Instant::now();
        let mut next = None;
        let mut now = t0;
        let mut dues = Vec::new();
        for _ in 0..10 {
            let due = cap_due(next, now, step);
            dues.push(due);
            next = Some(due + step);
            // The present waited until `due`; the game's next frame is ready 2 ms later.
            now = due.max(now) + Duration::from_millis(2);
        }
        for (n, due) in dues.iter().enumerate() {
            assert_eq!(*due, t0 + step * n as u32);
        }
        // A frame a little late: it goes at once (its time is past) and the steps keep their place.
        let late = t0 + step * 10 + Duration::from_millis(5);
        assert_eq!(cap_due(next, late, step), t0 + step * 10);
        // Behind by more than a step (a load): from now.
        let loaded = t0 + step * 30;
        assert_eq!(cap_due(next, loaded, step), loaded);
    }

    #[test]
    fn pacing_texts_keep_the_cap_by_default() {
        assert_eq!(Pacing::of_env(None), Pacing::Cap);
        assert_eq!(Pacing::of_env(Some("cap")), Pacing::Cap);
        assert_eq!(Pacing::of_env(Some(" Off ")), Pacing::Off);
        assert_eq!(Pacing::of_env(Some("smooth")), Pacing::Smooth);
        assert_eq!(Pacing::of_env(Some("1")), Pacing::Cap, "any other text keeps the cap");
        assert_eq!(Pacing::of_env(Some("")), Pacing::Cap);
    }

    #[test]
    fn only_off_and_smooth_shorten_the_clock() {
        let us = |d: Duration| d.as_micros();
        assert_eq!(us(interval_for(Duration::from_micros(33_333), false)), 33_333);
        assert_eq!(us(interval_for(Duration::from_micros(16_667), false)), 16_667);
        assert_eq!(us(interval_for(Duration::from_micros(33_333), true)), 3_333);
        assert_eq!(us(interval_for(Duration::from_micros(2_000), true)), 2_000);
    }

    /// The holds smooth pacing gives a fresh run of frames of these own times, microseconds.
    fn holds(frames: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let mut s = Smoother::new();
        frames.into_iter().map(|own| s.frame(own)).collect()
    }

    /// `n` frame times around `mean` microseconds, up to `spread` of it either way (a fixed
    /// pseudo-random series).
    fn uneven(n: usize, mean: u32, spread: f64) -> Vec<u32> {
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let u = (x >> 11) as f64 / (1u64 << 53) as f64;
                (f64::from(mean) * (1.0 + spread * (2.0 * u - 1.0))) as u32
            })
            .collect()
    }

    #[test]
    fn smooth_never_waits_for_a_cap_interval() {
        // Even frames at any rate: nothing held.
        for us in [4_000, 7_000, 10_000, 16_667, 22_000, 25_000, 33_333, 48_000] {
            assert!(holds(std::iter::repeat_n(us, 300)).iter().all(|&h| h == 0), "{us}");
        }
        // Frames 3 % either way are not held either.
        for mean in [8_000, 12_000, 22_000] {
            assert!(holds(uneven(600, mean, 0.035)).iter().all(|&h| h == 0), "{mean}");
        }
        // Uneven frames at 45 fps (16 to 31 ms): a held frame comes out at most at 0.92 of the
        // median (of frames of 31 ms at most), never at the 33.3 ms of a cap of 30.
        let frames = uneven(600, 22_000, 0.4);
        let held = holds(frames.iter().copied());
        assert!(held.iter().any(|&h| h > 0));
        assert!(frames.iter().zip(&held).filter(|(_, h)| **h > 0).all(|(f, h)| f + h <= 30_800 * 92 / 100));
    }

    #[test]
    fn smooth_holds_little() {
        // A frame much quicker than the median: held a tenth of the median at most.
        assert_eq!(smooth_hold(1_000, 20_000), 2_000);
        // A little quicker: to 0.92 of the median.
        assert_eq!(smooth_hold(18_000, 20_000), 400);
        // Within 8 % of it, or slower: nothing.
        assert_eq!(smooth_hold(18_400, 20_000), 0);
        assert_eq!(smooth_hold(19_000, 20_000), 0);
        assert_eq!(smooth_hold(40_000, 20_000), 0);
        // Nothing before it has seen a few frames.
        assert!(holds([20_000; SMOOTH_FIRST].into_iter().chain([1_000])).iter().take(SMOOTH_FIRST).all(|&h| h == 0));
        // Very uneven frames (10 to 30 ms): each hold within a tenth of the median, a few %
        // of the time in all.
        let frames = uneven(2_000, 20_000, 0.5);
        let held = holds(frames.iter().copied());
        assert!(held.iter().all(|&h| h <= 3_000), "{:?}", held.iter().max());
        let cost = held.iter().map(|&h| f64::from(h)).sum::<f64>() / frames.iter().map(|&f| f64::from(f)).sum::<f64>();
        assert!(cost < 0.05, "{cost}");
        // Steady frames, 10 % either way: held well under 1 % of the time.
        let frames = uneven(2_000, 16_667, 0.1);
        let held = holds(frames.iter().copied());
        let cost = held.iter().map(|&h| f64::from(h)).sum::<f64>() / frames.iter().map(|&f| f64::from(f)).sum::<f64>();
        assert!(cost < 0.01, "{cost}");
        // A load or hitch (over 250 ms) is left out of the median.
        let mut s = Smoother::new();
        for _ in 0..SMOOTH_FRAMES {
            s.frame(20_000);
        }
        s.frame(900_000);
        assert_eq!(s.median(), Some(20_000));
    }

    #[test]
    fn smooth_keeps_at_most_its_window_of_frames() {
        let mut s = Smoother::new();
        for _ in 0..10 * SMOOTH_FRAMES {
            s.frame(16_000);
        }
        assert_eq!(s.recent.len(), SMOOTH_FRAMES);
    }

    #[test]
    fn smooth_comes_down_within_half_a_second_of_a_heavy_scene() {
        // A menu at 48 ms, then the world at 16 ms: held a tenth of 48 ms for at most 16
        // frames, then not at all.
        let held = holds(std::iter::repeat_n(48_000, 300).chain(std::iter::repeat_n(16_000, 300)));
        let after = &held[300..];
        assert!(after[..SMOOTH_FRAMES / 2 + 1].iter().all(|&h| h <= 4_800), "{after:?}");
        assert!(after[SMOOTH_FRAMES / 2 + 1..].iter().all(|&h| h == 0), "{after:?}");
        let held_us: u32 = after.iter().sum();
        assert!(held_us < after.len() as u32 * 16_000 / 50, "{held_us}");
    }

    #[test]
    fn smooth_follows_the_game_as_it_gets_faster() {
        let mut s = Smoother::new();
        for _ in 0..100 {
            s.frame(20_000);
        }
        for _ in 0..=SMOOTH_FRAMES / 2 {
            s.frame(10_000);
        }
        assert_eq!(s.median(), Some(10_000));
        // Speeding up half a percent every frame (30 ms to 10 ms over 220 frames): the median
        // stays within a few frames of the game, and nothing is held.
        let mut s = Smoother::new();
        let mut us = 30_000.0f64;
        while us > 10_000.0 {
            assert_eq!(s.frame(us as u32), 0, "{us}");
            us *= 0.995;
        }
        assert!(s.median().is_some_and(|m| f64::from(m) < us * 1.1), "{:?} {us}", s.median());
    }
}
