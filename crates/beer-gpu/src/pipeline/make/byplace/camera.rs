//! The camera during cutscenes (with `BEER_PIPELINE_BY_PLACE=1`; on unless
//! `BEER_PIPELINE_BY_PLACE_CAMERA=0`): the title's camera as a second place
//! beside the player, and cinematics told from play.
//!
//! The pipelines by place follow the player. A cutscene's shots often stand
//! far from the player (a view over the city, a scene across the map): what
//! they draw would be made ahead around nobody. The camera's position is
//! noted once a frame on the thread that records the title's upscaler
//! dispatch, where the title's camera record can be read
//! (`crate::dlssfg::dispatched`, [`note_camera`]), and the by-place thread
//! ([`watch`], four times a second) compares it with the player's:
//!
//! - a **cinematic** begins when the camera stands more than [`FAR_M`] from
//!   the player for [`FAR_SAMPLES`] readings in a row, or jumps: moves more
//!   than [`JUMP_M`] beyond what the player moved between two readings (a
//!   cut; a teleport moves both); it ends after [`NEAR_SAMPLES`] readings in
//!   a row within [`NEAR_M`] with no jump, or [`LOST_S`] without a reading.
//!   Each is said at its start and its end.
//! - while one runs and the camera is more than [`AWAY_M`] from the player,
//!   its position is the **camera point** ([`Watch`], [`point_of`]): the
//!   cells around it are made ahead as the player's are, and nothing is
//!   released meanwhile ([`holds_release`], [`HOLD_RELEASE_S`] at most).
//!
//! Nothing is believed before the camera was once within [`NEAR_M`] of the
//! player: a camera record in other coordinates than the player's would
//! never be, and then this stays off (said once, after [`UNCALIBRATED_S`]).
//! The thresholds are kept wide: an ordinary third-person, vehicle or aim
//! camera stays within some 20 m of the player; a conversation's cuts move a
//! few metres and are not seen.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Camera to player (horizontally) beyond which a reading is "far", m.
pub(super) const FAR_M: f32 = 80.0;
/// Far readings in a row that begin a cinematic (half a second).
pub(super) const FAR_SAMPLES: u32 = 2;
/// Camera to player within which a reading is "near", m.
pub(super) const NEAR_M: f32 = 40.0;
/// Near readings in a row that end a cinematic (two seconds).
pub(super) const NEAR_SAMPLES: u32 = 8;
/// A camera move this much beyond the player's between two readings is a cut, m.
pub(super) const JUMP_M: f32 = 60.0;
/// Two readings further apart than this are not compared for a jump, s.
const JUMP_WINDOW_S: f64 = 0.6;
/// A cinematic with no reading for this long ends, s.
pub(super) const LOST_S: f64 = 5.0;
/// The camera's point is made ahead around only this far from the player (past the near ring), m.
pub(super) const AWAY_M: f32 = 50.0;
/// A camera reading older than this is not taken, s.
const FRESH_S: f64 = 1.0;
/// The release is held for a cinematic this long at most (one told by
/// mistake, a camera mode far from the player, must not stop it), s.
const HOLD_RELEASE_S: f64 = 300.0;
/// Readings this long without the camera ever near the player: said once, s.
const UNCALIBRATED_S: f64 = 300.0;

/// `BEER_PIPELINE_BY_PLACE_CAMERA`: on unless `0` (read once).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("BEER_PIPELINE_BY_PLACE_CAMERA").is_ok_and(|v| v.trim() == "0"))
}

/// The by-place thread runs and the switch is on: the camera is noted.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Called by the by-place thread as it starts.
pub(super) fn want_camera() {
    if on() && !WANTED.swap(true, Relaxed) {
        tracing::info!(
            far_m = FAR_M,
            near_m = NEAR_M,
            jump_m = JUMP_M,
            away_m = AWAY_M,
            "pipelines by place: the title's camera is a second place beside the player's during cinematics \
             (BEER_PIPELINE_BY_PLACE_CAMERA)"
        );
    }
}

/// Whether the camera is noted ([`note_camera`]).
#[inline]
pub(crate) fn camera_wanted() -> bool {
    WANTED.load(Relaxed)
}

/// The camera's last position and when it was read.
static CAMERA: Mutex<Option<([f32; 3], Instant)>> = Mutex::new(None);

/// The title's camera matrix for the frame being recorded (rows right, up,
/// back and position in the world, `crate::dlssfg::Camera`): its position
/// noted for [`watch`].
pub(crate) fn note_camera(matrix: &[[f32; 4]; 4]) {
    let p = [matrix[3][0], matrix[3][1], matrix[3][2]];
    if !sane(p) {
        return;
    }
    *CAMERA.lock().unwrap_or_else(|e| e.into_inner()) = Some((p, Instant::now()));
}

fn sane(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite() && v.abs() < 50_000.0) && p.iter().any(|v| *v != 0.0)
}

fn fresh_camera() -> Option<[f32; 3]> {
    let c = *CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    c.filter(|(_, at)| at.elapsed().as_secs_f64() <= FRESH_S).map(|(p, _)| p)
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// What a reading changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Event {
    Began { jump: bool, distance: f32 },
    Ended { secs: f64, jumps: u32, lost: bool },
}

/// The cinematic detector: readings of the player and the camera in, the
/// begin and end out. Pure (times given), for the tests.
#[derive(Default, Debug)]
pub(super) struct Watch {
    /// The camera was once within [`NEAR_M`] of the player.
    calibrated: bool,
    /// When the cinematic under way began.
    began: Option<f64>,
    far_run: u32,
    near_run: u32,
    jumps: u32,
    /// The last reading: time, player, camera.
    last: Option<(f64, [f32; 3], [f32; 3])>,
}

impl Watch {
    /// A reading at `t` (s).
    pub(super) fn step(&mut self, t: f64, player: [f32; 3], camera: [f32; 3]) -> Option<Event> {
        let d = horizontal(player, camera);
        if d <= NEAR_M {
            self.calibrated = true;
        }
        let jump = matches!(self.last, Some((t0, p0, c0))
            if t - t0 <= JUMP_WINDOW_S && distance(c0, camera) - distance(p0, player) > JUMP_M);
        self.last = Some((t, player, camera));
        if !self.calibrated {
            return None;
        }
        if d > FAR_M {
            self.far_run += 1;
            self.near_run = 0;
        } else if d <= NEAR_M {
            self.near_run += 1;
            self.far_run = 0;
        } else {
            self.far_run = 0;
            self.near_run = 0;
        }
        match self.began {
            None if jump || self.far_run >= FAR_SAMPLES => {
                self.began = Some(t);
                self.jumps = u32::from(jump);
                Some(Event::Began { jump, distance: d })
            }
            None => None,
            Some(t0) => {
                if jump {
                    self.jumps += 1;
                    self.near_run = 0;
                }
                (self.near_run >= NEAR_SAMPLES).then(|| self.end(t - t0, false))
            }
        }
    }

    /// No reading at `t`: a cinematic with none for [`LOST_S`] ends.
    pub(super) fn none(&mut self, t: f64) -> Option<Event> {
        let t0 = self.began?;
        let last = self.last.map_or(t0, |(at, _, _)| at);
        (t - last >= LOST_S).then(|| self.end(t - t0, true))
    }

    fn end(&mut self, secs: f64, lost: bool) -> Event {
        self.began = None;
        self.far_run = 0;
        self.near_run = 0;
        Event::Ended { secs, jumps: std::mem::take(&mut self.jumps), lost }
    }

    pub(super) fn active(&self) -> bool {
        self.began.is_some()
    }

    pub(super) fn calibrated(&self) -> bool {
        self.calibrated
    }
}

/// The camera's point while a cinematic runs and it stands [`AWAY_M`] or
/// more from the player.
pub(super) fn point_of(active: bool, player: [f32; 3], camera: [f32; 3]) -> Option<[f32; 3]> {
    (active && horizontal(player, camera) >= AWAY_M).then_some(camera)
}

struct State {
    watch: Watch,
    t0: Instant,
    count: u64,
    secs: f64,
    said_uncalibrated: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Whether the release is held: a cinematic runs, for less than [`HOLD_RELEASE_S`].
pub(super) fn holds_release() -> bool {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| {
        s.watch.began.is_some_and(|b| s.t0.elapsed().as_secs_f64() - b < HOLD_RELEASE_S)
    })
}

/// The cinematics so far: how many, and their seconds.
pub(super) fn cinematics() -> (u64, f64) {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0.0), |s| (s.count, s.secs))
}

/// On the by-place thread, about four times a second: the player's position
/// now (`None`: not readable, the menu), the camera's last ([`note_camera`]);
/// a cinematic's start and end said. The camera's point to make ahead
/// around, if any.
pub(super) fn watch(player: Option<[f32; 3]>) -> Option<[f32; 3]> {
    if !camera_wanted() {
        return None;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(|| State {
        watch: Watch::default(),
        t0: Instant::now(),
        count: 0,
        secs: 0.0,
        said_uncalibrated: false,
    });
    let t = s.t0.elapsed().as_secs_f64();
    let camera = fresh_camera();
    let event = match (player, camera) {
        (Some(p), Some(c)) => s.watch.step(t, p, c),
        _ => s.watch.none(t),
    };
    match event {
        Some(Event::Began { jump, distance }) => {
            tracing::info!(
                why = if jump { "a camera jump" } else { "the camera far from the player" },
                camera_to_player_m = format_args!("{distance:.0}"),
                "pipelines by place: cinematic began, made ahead around the camera too (BEER_PIPELINE_BY_PLACE_CAMERA)"
            );
        }
        Some(Event::Ended { secs, jumps, lost }) => {
            s.count += 1;
            s.secs += secs;
            tracing::info!(
                s = format_args!("{secs:.1}"),
                cuts = jumps,
                camera_lost = lost,
                "pipelines by place: cinematic ended (BEER_PIPELINE_BY_PLACE_CAMERA)"
            );
        }
        None => {}
    }
    if !s.watch.calibrated() && !s.said_uncalibrated && t >= UNCALIBRATED_S && player.is_some() && camera.is_some() {
        s.said_uncalibrated = true;
        tracing::warn!(
            "pipelines by place: the camera was never near the player in {UNCALIBRATED_S:.0} s; no cinematic is told \
             (its record may not be in world coordinates on this build)"
        );
    }
    match (player, camera) {
        (Some(p), Some(c)) => point_of(s.watch.active(), p, c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: [f32; 3] = [100.0, 100.0, 10.0];

    fn at(x: f32) -> [f32; 3] {
        [P[0] + x, P[1], P[2]]
    }

    #[test]
    fn nothing_before_the_camera_was_near_the_player() {
        let mut w = Watch::default();
        for i in 0..10 {
            assert_eq!(w.step(f64::from(i) * 0.25, P, at(500.0)), None);
        }
        assert!(!w.calibrated() && !w.active());
        // Near once: from then on far readings begin one.
        assert_eq!(w.step(3.0, P, at(5.0)), None);
        assert_eq!(w.step(3.25, P, at(200.0)), Some(Event::Began { jump: true, distance: 200.0 }));
    }

    #[test]
    fn far_for_half_a_second_begins_and_two_near_seconds_end() {
        let mut w = Watch::default();
        assert_eq!(w.step(0.0, P, at(10.0)), None);
        // Drifting out (no jump: 30 m a reading) to far.
        assert_eq!(w.step(0.25, P, at(40.0)), None);
        assert_eq!(w.step(0.5, P, at(70.0)), None);
        assert_eq!(w.step(0.75, P, at(90.0)), None);
        assert_eq!(w.step(1.0, P, at(95.0)), Some(Event::Began { jump: false, distance: 95.0 }));
        assert!(w.active());
        let mut t = 1.0;
        let mut x = 95.0;
        // Back near slowly; seven near readings are not enough.
        while x > 20.0 {
            t += 0.25;
            x -= 25.0;
            assert_eq!(w.step(t, P, at(x)), None);
        }
        let mut ended = None;
        for _ in 0..NEAR_SAMPLES {
            t += 0.25;
            ended = w.step(t, P, at(10.0));
            if ended.is_some() {
                break;
            }
        }
        assert!(matches!(ended, Some(Event::Ended { jumps: 0, lost: false, .. })), "{ended:?}");
        assert!(!w.active());
    }

    #[test]
    fn a_cut_is_a_jump_and_a_teleport_is_not() {
        let mut w = Watch::default();
        assert_eq!(w.step(0.0, P, at(5.0)), None);
        // The player and the camera move 500 m together: a teleport.
        let q = [P[0] + 500.0, P[1], P[2]];
        assert_eq!(w.step(0.25, q, [q[0] + 5.0, q[1], q[2]]), None);
        assert!(!w.active());
        // The camera alone moves 70 m (within 80 m of the player): a cut.
        assert_eq!(
            w.step(0.5, q, [q[0] + 5.0, q[1] + 70.0, q[2]]),
            Some(Event::Began { jump: true, distance: (5.0f32).hypot(70.0) })
        );
        // Readings far apart in time are not compared.
        let mut v = Watch::default();
        assert_eq!(v.step(0.0, P, at(5.0)), None);
        assert_eq!(v.step(2.0, P, at(70.0)), None);
    }

    #[test]
    fn a_lost_camera_ends_it() {
        let mut w = Watch::default();
        w.step(0.0, P, at(5.0));
        // (95 m in a quarter second: a cut.)
        assert!(matches!(w.step(0.25, P, at(100.0)), Some(Event::Began { jump: true, .. })));
        assert_eq!(w.none(3.0), None);
        assert!(matches!(w.none(5.6), Some(Event::Ended { lost: true, .. })));
        assert_eq!(w.none(9.0), None);
    }

    #[test]
    fn the_point_only_while_away_in_a_cinematic() {
        assert_eq!(point_of(false, P, at(500.0)), None);
        assert_eq!(point_of(true, P, at(30.0)), None);
        assert_eq!(point_of(true, P, at(500.0)), Some(at(500.0)));
    }

    #[test]
    fn camera_readings_are_checked() {
        assert!(sane([1.0, 2.0, 3.0]));
        assert!(!sane([0.0; 3]));
        assert!(!sane([f32::NAN, 1.0, 1.0]));
        assert!(!sane([60_000.0, 1.0, 1.0]));
    }
}
