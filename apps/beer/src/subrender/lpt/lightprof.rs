//! `BEER_LIGHTING_PROF=1` (off): how long the lighting phase's parts and
//! phase 11's parts take on their recording threads. Every 120 frames a line
//! gives each part's mean time a frame (A is the whole phase when it is not
//! split, A1 when it is), and the mean time parts B and C waited on the
//! parts before them. Phase 11 has a line of its own. Only the exec call's
//! timing is added (the call is replaced for this if nothing else replaced
//! it); nothing about how the phases run changes.

use std::sync::{Mutex, OnceLock};

use super::split::Part;

/// Frames a line is over.
const FRAMES: u64 = 120;
/// Lighting parts shorter than this (microseconds) are not counted: a phase
/// that had nothing to do this frame.
const LIGHT_LEAST_US: u64 = 1_000;
/// Phase 11's parts shorter than this are not counted.
const SCENE_LEAST_US: u64 = 500;

/// `BEER_LIGHTING_PROF=1`.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = beer_core::switch::on("BEER_LIGHTING_PROF");
        if on {
            tracing::info!(
                "subrender: the lighting and phase 11 parts' times, a line every {FRAMES} frames (BEER_LIGHTING_PROF=1)"
            );
        }
        on
    })
}

/// Sums since the last line, microseconds.
#[derive(Default, Debug, PartialEq)]
struct Sums {
    frames: u64,
    a: u64,
    a2: u64,
    b: u64,
    c: u64,
    b_wait: u64,
    c_wait: u64,
    scene_frames: u64,
    scene_a: u64,
    scene_b: u64,
}

impl Sums {
    const fn new() -> Self {
        Sums { frames: 0, a: 0, a2: 0, b: 0, c: 0, b_wait: 0, c_wait: 0, scene_frames: 0, scene_a: 0, scene_b: 0 }
    }

    /// A task of `part` ran for `us` (its waits included), `waited` of it on
    /// another part. The line to log when a line's frames are done.
    fn add(&mut self, part: Part, us: u64, waited: u64) -> Option<String> {
        let ms = |sum: u64| sum as f64 / (FRAMES as f64 * 1000.0);
        match part {
            Part::LightingB => {
                self.b_wait += waited;
                if us >= LIGHT_LEAST_US {
                    self.b += us;
                }
            }
            Part::LightingC => {
                self.c_wait += waited;
                if us >= LIGHT_LEAST_US {
                    self.c += us;
                }
            }
            Part::LightingA2 if us >= LIGHT_LEAST_US => self.a2 += us,
            Part::Lighting if us >= LIGHT_LEAST_US => {
                self.a += us;
                self.frames += 1;
                if self.frames.is_multiple_of(FRAMES) {
                    let line = format!(
                        "lighting parts, mean a frame over {FRAMES} frames: A {:.2} ms, A2 {:.2} ms, B {:.2} ms (waited \
                         {:.2} ms), C {:.2} ms (waited {:.2} ms)",
                        ms(self.a),
                        ms(self.a2),
                        ms(self.b),
                        ms(self.b_wait),
                        ms(self.c),
                        ms(self.c_wait)
                    );
                    let scene = (self.scene_frames, self.scene_a, self.scene_b);
                    *self = Sums { scene_frames: scene.0, scene_a: scene.1, scene_b: scene.2, ..Sums::new() };
                    return Some(line);
                }
            }
            Part::SceneB if us >= SCENE_LEAST_US => self.scene_b += us,
            Part::Scene if us >= SCENE_LEAST_US => {
                self.scene_a += us;
                self.scene_frames += 1;
                if self.scene_frames.is_multiple_of(FRAMES) {
                    let line = format!(
                        "phase 11 parts, mean a frame over {FRAMES} frames: A {:.2} ms, B {:.2} ms",
                        ms(self.scene_a),
                        ms(self.scene_b)
                    );
                    (self.scene_frames, self.scene_a, self.scene_b) = (0, 0, 0);
                    return Some(line);
                }
            }
            _ => {}
        }
        None
    }
}

static SUMS: Mutex<Sums> = Mutex::new(Sums::new());

/// A task of `part` ran for `us` microseconds, `waited` of them on another
/// part (`BEER_LIGHTING_PROF`).
pub(super) fn record(part: Part, us: u64, waited: u64) {
    if matches!(part, Part::None) {
        return;
    }
    let line = SUMS.lock().unwrap_or_else(|e| e.into_inner()).add(part, us, waited);
    if let Some(line) = line {
        tracing::info!("subrender: {line} (BEER_LIGHTING_PROF)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_every_120_lighting_frames_with_the_means() {
        let mut s = Sums::new();
        for k in 0..FRAMES {
            assert!(s.add(Part::LightingA2, 6_000, 0).is_none());
            assert!(s.add(Part::LightingB, 7_500, 1_200).is_none());
            assert!(s.add(Part::LightingC, 5_500, 300).is_none());
            let line = s.add(Part::Lighting, 5_000, 0);
            assert_eq!(line.is_some(), k == FRAMES - 1);
            if let Some(line) = line {
                assert!(line.contains("A 5.00 ms, A2 6.00 ms, B 7.50 ms (waited 1.20 ms), C 5.50 ms (waited 0.30 ms)"), "{line}");
            }
        }
        // Back to nothing after a line.
        assert_eq!(s, Sums::new());
    }

    #[test]
    fn short_parts_and_other_phases_are_not_counted() {
        let mut s = Sums::new();
        assert!(s.add(Part::Lighting, 999, 0).is_none());
        assert!(s.add(Part::LightingA2, 10, 0).is_none());
        assert!(s.add(Part::None, 50_000, 0).is_none());
        assert_eq!(s, Sums::new());
        // A short B's wait is still counted.
        s.add(Part::LightingB, 10, 40);
        assert_eq!(s.b_wait, 40);
    }

    #[test]
    fn phase_11_has_a_line_of_its_own() {
        let mut s = Sums::new();
        let mut lines = 0;
        for _ in 0..FRAMES {
            s.add(Part::SceneB, 5_200, 0);
            if let Some(line) = s.add(Part::Scene, 4_800, 0) {
                assert!(line.contains("A 4.80 ms, B 5.20 ms"), "{line}");
                lines += 1;
            }
        }
        assert_eq!(lines, 1);
        assert_eq!((s.scene_frames, s.scene_a, s.scene_b), (0, 0, 0));
    }
}
