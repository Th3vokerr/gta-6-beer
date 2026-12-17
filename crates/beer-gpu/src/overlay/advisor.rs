//! The performance advisor: what limits the frame rate now (the `limiter`
//! rows of the performance panel, F9, and a line of the settings menu,
//! F10), and an alert at the top of the picture when memory runs out in a
//! way the player can do something about: the card's memory past its
//! budget while the frames suffer, or the PC's memory (RAM and pagefile)
//! or the shared GPU memory nearly gone.
//!
//! Its advice keeps the order onboarding recommends in: DLSS 5 when it is
//! on, then a lower upscaler mode, then Ray Reconstruction, then (for the
//! card's memory) texture detail.
//!
//! Cost: one call a second from the frame line (`super::perf::second`),
//! on the thread that counts presents: the system's memory figures and the
//! layer's own atomics. Frames at the cap are `FPS cap` and raise nothing.
//! An alert shows only after its problem lasted [`SUSTAIN`] and clears
//! after [`RECOVER`] without it; after clearing, the same alert waits
//! [`COOLDOWN`] before it can build up again. `perf_alerts = off` shows no
//! alert; the limiter rows stay.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{Band, Panel, Row, Span, Tone};

/// A problem lasts this long before its alert shows.
pub const SUSTAIN: Duration = Duration::from_secs(5);
/// An alert clears after its problem is gone this long.
pub const RECOVER: Duration = Duration::from_secs(3);
/// After an alert cleared, the same alert can build up again after this.
pub const COOLDOWN: Duration = Duration::from_secs(180);

/// The card's memory in use, as a share of its budget, that is nearly full
/// while the frames suffer.
const VRAM_NEAR_SHARE: f64 = 0.97;
/// Streaming pressure (`crate::cardmem::pressure_level`) from which the
/// layer thins distant textures to stay in the card's memory.
const VRAM_PRESSURE_LEVEL: u32 = 2;
/// What the PC can still commit (RAM and pagefile) under which it is low.
const LOW_COMMIT: u64 = 2 << 30;
/// The shared GPU memory in use, as a share of its budget, that is full.
const SHARED_FULL_SHARE: f64 = 0.90;
/// Shared GPU memory under this is not worth an alert, full or not.
const SHARED_LEAST: u64 = 1 << 30;
/// Pipelines queued that limit the frames.
const MANY_PIPELINES: u64 = 10;
/// The card's busy share (percent) from which it is the limit.
const GPU_BOUND_BUSY: f32 = 85.0;
/// The share of the cap from which the cap is the limit.
const CAP_SHARE: f32 = 0.95;
/// The share of the cap under which capped frames suffer.
const CAP_IMPAIRED: f32 = 0.90;
/// Frames a second under which frames without a cap suffer.
const UNCAPPED_IMPAIRED: f32 = 45.0;
/// Render width over output width above which a lower upscaler mode is
/// still there to pick (Performance renders half the width).
const LOWER_MODE_ABOVE: f32 = 0.55;

/// `perf_alerts`: whether alerts show (the limiter rows always do).
static ALERTS: AtomicBool = AtomicBool::new(true);

/// Turns the alerts on or off; an alert showing goes at once.
pub fn ask_alerts(on: bool) {
    ALERTS.store(on, Ordering::Relaxed);
    if !on {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.tracks = Default::default();
        if state.shown.take().is_some() {
            super::hide_alert_at_top();
        }
    }
}

/// A memory segment group's use and budget, bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub used: u64,
    pub budget: u64,
}

impl Usage {
    fn share_at_least(self, share: f64) -> bool {
        self.used as f64 >= self.budget as f64 * share
    }
}

/// What one second showed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sample {
    /// The title's frames a second.
    pub fps: Option<f32>,
    /// The card's busy share, percent.
    pub gpu_busy: Option<f32>,
    pub vram: Option<Usage>,
    pub shared: Option<Usage>,
    pub pressure_level: u32,
    /// What the PC can still commit, bytes.
    pub commit_left: Option<u64>,
    /// Pipelines being made and queued.
    pub pipelines: u64,
    /// The title's frame cap; `None` without one.
    pub cap: Option<u32>,
    /// Render width over output width while DLSS upscales.
    pub render_ratio: Option<f32>,
    pub neural_rendering: bool,
    pub ray_reconstruction: bool,
}

/// What helps, in onboarding's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    NeuralRendering,
    LowerMode,
    RayReconstruction,
    Textures,
    /// Nothing left to lower in Beer's settings.
    None,
}

impl Fix {
    /// For the panel's `try` row, at most [`VALUE_MOST`] characters.
    fn short(self) -> &'static str {
        match self {
            Fix::NeuralRendering => "DLSS 5 off",
            Fix::LowerMode => "lower DLSS mode",
            Fix::RayReconstruction => "Ray Reconstr. off",
            Fix::Textures => "lower textures",
            Fix::None => "",
        }
    }

    /// For a sentence: "Try <this>."
    fn long(self) -> &'static str {
        match self {
            Fix::NeuralRendering => "turning DLSS 5 off",
            Fix::LowerMode => "a lower upscaler mode",
            Fix::RayReconstruction => "turning Ray Reconstruction off",
            Fix::Textures => "a lower texture detail",
            Fix::None => "",
        }
    }
}

/// What frees the card's time: DLSS 5, a lower mode, Ray Reconstruction.
fn gpu_fix(s: &Sample) -> Fix {
    if s.neural_rendering {
        Fix::NeuralRendering
    } else if s.render_ratio.is_some_and(|r| r > LOWER_MODE_ABOVE) {
        Fix::LowerMode
    } else if s.ray_reconstruction {
        Fix::RayReconstruction
    } else {
        Fix::None
    }
}

/// What frees the card's memory: those, then texture detail.
fn vram_fix(s: &Sample) -> Fix {
    match gpu_fix(s) {
        Fix::None => Fix::Textures,
        fix => fix,
    }
}

/// What limits the frame rate now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Diagnosis {
    /// No figures yet.
    Measuring,
    FrameCap { cap: u32 },
    VramFull { usage: Option<Usage>, fix: Fix },
    LowMemory { left: u64 },
    SharedFull { usage: Usage },
    Pipelines { queued: u64 },
    GpuBound { busy: f32, fix: Fix },
    CpuBound { busy: f32 },
}

/// Whether the frames suffer: under 90% of the cap, or under
/// [`UNCAPPED_IMPAIRED`] without one. Not known is not.
fn impaired(s: &Sample) -> bool {
    match (s.fps, s.cap) {
        (Some(fps), Some(cap)) => fps < cap as f32 * CAP_IMPAIRED,
        (Some(fps), None) => fps < UNCAPPED_IMPAIRED,
        (None, _) => false,
    }
}

fn at_cap(s: &Sample) -> Option<u32> {
    let (cap, fps) = (s.cap.filter(|&c| c > 0)?, s.fps?);
    (fps >= cap as f32 * CAP_SHARE).then_some(cap)
}

fn vram_full(s: &Sample) -> bool {
    impaired(s)
        && (s.vram.is_some_and(|v| v.used > v.budget || v.share_at_least(VRAM_NEAR_SHARE))
            || s.pressure_level >= VRAM_PRESSURE_LEVEL)
}

fn low_commit(s: &Sample) -> Option<u64> {
    s.commit_left.filter(|&left| left < LOW_COMMIT)
}

fn shared_full(s: &Sample) -> Option<Usage> {
    s.shared.filter(|u| u.used >= SHARED_LEAST && u.share_at_least(SHARED_FULL_SHARE))
}

/// The PC's memory first (it can end the game), then the card's, the
/// pipelines being made, the cap, and which of the card and the processor
/// the frames wait on.
pub fn diagnose(s: &Sample) -> Diagnosis {
    if let Some(left) = low_commit(s) {
        return Diagnosis::LowMemory { left };
    }
    if let Some(usage) = shared_full(s).filter(|_| impaired(s)) {
        return Diagnosis::SharedFull { usage };
    }
    if vram_full(s) {
        return Diagnosis::VramFull { usage: s.vram, fix: vram_fix(s) };
    }
    if s.pipelines >= MANY_PIPELINES && impaired(s) {
        return Diagnosis::Pipelines { queued: s.pipelines };
    }
    if let Some(cap) = at_cap(s) {
        return Diagnosis::FrameCap { cap };
    }
    let Some(busy) = s.gpu_busy.filter(|b| b.is_finite()) else {
        return Diagnosis::Measuring;
    };
    if busy >= GPU_BOUND_BUSY {
        Diagnosis::GpuBound { busy, fix: gpu_fix(s) }
    } else {
        Diagnosis::CpuBound { busy }
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// The longest value of the panel's rows after their labels.
pub const VALUE_MOST: usize = 21;
/// The longest line [`Diagnosis::sentence`] makes: what the settings
/// menu's row holds.
pub const SENTENCE_MOST: usize = 64;

impl Diagnosis {
    /// The `limiter` row's value and its tone, at most [`VALUE_MOST`].
    pub fn short(&self) -> (String, Tone) {
        match *self {
            Diagnosis::Measuring => ("measuring".into(), Tone::Dim),
            Diagnosis::FrameCap { cap } => (format!("FPS cap ({cap})"), Tone::Value),
            Diagnosis::VramFull { .. } => ("video memory full".into(), Tone::Fixed),
            Diagnosis::LowMemory { left } => (format!("PC memory {:.1} GB left", gb(left)), Tone::Fixed),
            Diagnosis::SharedFull { .. } => ("shared memory full".into(), Tone::Fixed),
            Diagnosis::Pipelines { queued } => (format!("{queued} shaders queued"), Tone::Fixed),
            Diagnosis::GpuBound { busy, .. } => (format!("GPU ({busy:.0}% busy)"), Tone::Value),
            Diagnosis::CpuBound { busy } => (format!("CPU (GPU {busy:.0}%)"), Tone::Value),
        }
    }

    /// The fix for the panel's `try` row, if there is one.
    pub fn fix(&self) -> Option<Fix> {
        match *self {
            Diagnosis::VramFull { fix, .. } | Diagnosis::GpuBound { fix, .. } if fix != Fix::None => Some(fix),
            _ => None,
        }
    }

    /// One line for the settings menu, at most [`SENTENCE_MOST`].
    pub fn sentence(&self) -> String {
        let fix = self.fix().map_or(String::new(), |f| format!(" Try {}.", f.long()));
        match *self {
            Diagnosis::Measuring => "Limiter: measuring.".into(),
            Diagnosis::FrameCap { cap } => format!("Limiter: FPS cap ({cap}). Frames keep to the cap."),
            Diagnosis::VramFull { .. } => format!("Limiter: video memory full.{fix}"),
            Diagnosis::LowMemory { left } => {
                format!("Limiter: PC memory, {:.1} GB left. Close other programs.", gb(left))
            }
            Diagnosis::SharedFull { .. } => "Limiter: shared GPU memory full. Close other programs.".into(),
            Diagnosis::Pipelines { queued } => format!("Limiter: {queued} shaders being made."),
            Diagnosis::GpuBound { busy, .. } => format!("Limiter: GPU ({busy:.0}% busy).{fix}"),
            Diagnosis::CpuBound { busy } => format!("Limiter: CPU (GPU {busy:.0}% busy)."),
        }
    }
}

/// The alerts, each with its own timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Vram = 0,
    Memory = 1,
    Shared = 2,
}

const KINDS: [Kind; 3] = [Kind::Vram, Kind::Memory, Kind::Shared];

/// Whether `kind`'s problem is there in `s`: the card's memory only while
/// the frames suffer (at the cap it is not a problem).
fn problem(kind: Kind, s: &Sample) -> bool {
    match kind {
        Kind::Vram => vram_full(s),
        Kind::Memory => low_commit(s).is_some(),
        Kind::Shared => impaired(s) && shared_full(s).is_some(),
    }
}

/// One alert's timing.
#[derive(Debug, Clone, Copy, Default)]
struct Track {
    /// Since when the problem has lasted (while not shown).
    since: Option<Instant>,
    /// Shown; with the time the problem was last there.
    shown: Option<Instant>,
    /// Cleared then: no new build-up before [`COOLDOWN`] after it.
    cleared: Option<Instant>,
}

impl Track {
    /// Moves on to `now` with the problem there or not; whether it shows.
    fn step(&mut self, now: Instant, there: bool) -> bool {
        if let Some(last) = self.shown {
            if there {
                self.shown = Some(now);
            } else if now.duration_since(last) >= RECOVER {
                (self.shown, self.since, self.cleared) = (None, None, Some(now));
            }
            return self.shown.is_some();
        }
        let cooling = self.cleared.is_some_and(|at| now.duration_since(at) < COOLDOWN);
        if !there || cooling {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) >= SUSTAIN {
            self.shown = Some(now);
        }
        self.shown.is_some()
    }
}

/// Columns of the alert panel.
const ALERT_COLUMNS: u16 = 50;

/// The alert for `kind` as `s` has it: a heading and what to do.
fn alert_lines(kind: Kind, s: &Sample) -> [String; 2] {
    match kind {
        Kind::Vram => {
            let figures = s.vram.map_or(String::new(), |v| format!(": {:.1} of {:.1} GB", gb(v.used), gb(v.budget)));
            [format!("Video memory full{figures}"), format!("Try {} in F10.", vram_fix(s).long())]
        }
        Kind::Memory => [
            format!("PC memory nearly gone: {:.1} GB left", gb(s.commit_left.unwrap_or(0))),
            "Close other programs. Pagefile: System managed.".into(),
        ],
        Kind::Shared => ["Shared GPU memory nearly full".into(), "Close other programs, or lower texture detail.".into()],
    }
}

fn alert_panel(lines: &[String; 2]) -> Panel {
    let span = |column, text: &str, tone| Span { column, text: text.to_owned(), tone };
    Panel {
        columns: ALERT_COLUMNS,
        rows: vec![
            Row { band: Band::Plain, spans: vec![span(0, &lines[0], Tone::Fixed)] },
            Row { band: Band::Plain, spans: vec![span(0, &lines[1], Tone::Text)] },
        ],
    }
}

struct State {
    tracks: [Track; KINDS.len()],
    /// The alert's lines as drawn.
    shown: Option<[String; 2]>,
    latest: Option<Diagnosis>,
}

static STATE: Mutex<State> =
    Mutex::new(State { tracks: [Track { since: None, shown: None, cleared: None }; 3], shown: None, latest: None });

/// What limits the frames, as of the last second.
pub fn latest() -> Option<Diagnosis> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).latest
}

/// The settings menu's line; `None` before the first second.
pub fn status() -> Option<String> {
    latest().map(|d| d.sentence())
}

/// The second just counted: the frame rate and the card's busy share.
pub(crate) fn second(fps: f64, gpu_busy: f32) {
    let sample = gather(fps, gpu_busy);
    let now = Instant::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.latest = Some(diagnose(&sample));
    if !ALERTS.load(Ordering::Relaxed) || crate::pipeline::startup_active() {
        return;
    }
    let mut showing = None;
    for kind in KINDS {
        let there = problem(kind, &sample);
        // Every track moves on; the first that shows is the one drawn.
        if state.tracks[kind as usize].step(now, there) && showing.is_none() {
            showing = Some(kind);
        }
    }
    match showing {
        Some(kind) => {
            let lines = alert_lines(kind, &sample);
            // Drawn again only for new text, or when the progress panel
            // took the place and gave it back.
            if state.shown.as_ref() != Some(&lines) || !super::alert_on_top() {
                if super::show_alert_at_top(alert_panel(&lines)) {
                    state.shown = Some(lines);
                } else {
                    state.shown = None;
                }
            }
        }
        None => {
            if state.shown.take().is_some() {
                super::hide_alert_at_top();
            }
        }
    }
}

fn gather(fps: f64, gpu_busy: f32) -> Sample {
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let usage = |g: [u64; 4]| (g[0] > 0).then_some(Usage { used: g[1], budget: g[0] });
    // The queue's count holds those being made too.
    let [_, _, _, waiting] = crate::pipeline::host_counts();
    Sample {
        fps: (fps.is_finite() && fps > 0.0).then_some(fps as f32),
        gpu_busy: gpu_busy.is_finite().then_some(gpu_busy),
        vram: groups.and_then(|g| usage(g[0])),
        shared: groups.and_then(|g| usage(g[1])),
        pressure_level: crate::cardmem::pressure_level(),
        commit_left: commit_left(),
        pipelines: waiting,
        cap: crate::frame::cap_fps(),
        render_ratio: crate::dlss::render_ratio(),
        neural_rendering: crate::dlss::nr::asked(),
        ray_reconstruction: crate::rr::asked(),
    }
}

/// What the PC can still commit (RAM and pagefile), bytes.
fn commit_left() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
        ok.then_some(m.ullAvailPageFile)
    }
    #[cfg(not(windows))]
    None
}

/// The panel's rows: what limits the frames and, when there is one, what
/// to try.
pub(crate) fn rows() -> Vec<(&'static str, String, Tone)> {
    let Some(d) = latest() else {
        return vec![("limiter", "measuring".into(), Tone::Dim)];
    };
    let (value, tone) = d.short();
    let mut rows = vec![("limiter", value, tone)];
    if let Some(fix) = d.fix() {
        rows.push(("try", fix.short().into(), Tone::Value));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn sample() -> Sample {
        Sample {
            fps: Some(30.0),
            gpu_busy: Some(60.0),
            vram: Some(Usage { used: 8 * GB, budget: 11 * GB }),
            shared: Some(Usage { used: GB / 2, budget: 16 * GB }),
            commit_left: Some(20 * GB),
            cap: Some(30),
            render_ratio: Some(0.58),
            ray_reconstruction: true,
            ..Sample::default()
        }
    }

    #[test]
    fn frames_at_the_cap_are_the_cap_and_raise_nothing() {
        let mut s = sample();
        s.gpu_busy = Some(97.0);
        s.vram = Some(Usage { used: 11 * GB, budget: 11 * GB });
        assert_eq!(diagnose(&s), Diagnosis::FrameCap { cap: 30 });
        assert!(KINDS.iter().all(|&k| !problem(k, &s)));
    }

    #[test]
    fn the_advice_keeps_onboardings_order() {
        let mut s = sample();
        s.fps = Some(24.0);
        s.gpu_busy = Some(97.0);
        assert_eq!(diagnose(&s), Diagnosis::GpuBound { busy: 97.0, fix: Fix::LowerMode });
        s.neural_rendering = true;
        assert_eq!(gpu_fix(&s), Fix::NeuralRendering);
        s.neural_rendering = false;
        s.render_ratio = Some(0.5);
        assert_eq!(gpu_fix(&s), Fix::RayReconstruction);
        s.ray_reconstruction = false;
        assert_eq!(gpu_fix(&s), Fix::None);
        assert_eq!(vram_fix(&s), Fix::Textures);
        assert_eq!(diagnose(&s).fix(), None);
        s.gpu_busy = Some(50.0);
        assert_eq!(diagnose(&s), Diagnosis::CpuBound { busy: 50.0 });
    }

    #[test]
    fn memory_comes_first_and_the_pc_s_whatever_the_frames() {
        let mut s = sample();
        s.commit_left = Some(GB);
        assert_eq!(diagnose(&s), Diagnosis::LowMemory { left: GB });
        assert!(problem(Kind::Memory, &s));
        s.commit_left = Some(20 * GB);
        s.fps = Some(20.0);
        s.vram = Some(Usage { used: 12 * GB, budget: 11 * GB });
        assert!(matches!(diagnose(&s), Diagnosis::VramFull { fix: Fix::LowerMode, .. }));
        assert!(problem(Kind::Vram, &s));
    }

    #[test]
    fn an_alert_waits_for_its_problem_to_last_and_cools_down() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut track = Track::default();
        assert!(!track.step(at(0), true));
        assert!(!track.step(at(4), true));
        assert!(track.step(at(5), true));
        assert!(track.step(at(7), false));
        assert!(!track.step(at(8), false));
        // Cooling down: the problem back does not build up.
        assert!(!track.step(at(20), true));
        assert!(!track.step(at(30), true));
        assert!(!track.step(at(8 + 180), true));
        assert!(track.step(at(8 + 185), true));
        // A short problem never shows.
        let mut short = Track::default();
        for s in 0..20 {
            assert!(!short.step(at(s), s % 4 != 3));
        }
    }

    #[test]
    fn every_text_fits_its_place() {
        let usage = Some(Usage { used: 9999 * GB, budget: 9999 * GB });
        let all = [
            Diagnosis::Measuring,
            Diagnosis::FrameCap { cap: 300 },
            Diagnosis::VramFull { usage, fix: Fix::RayReconstruction },
            Diagnosis::LowMemory { left: 2 * GB - 1 },
            Diagnosis::SharedFull { usage: usage.unwrap() },
            Diagnosis::Pipelines { queued: 99_999 },
            Diagnosis::GpuBound { busy: 100.0, fix: Fix::RayReconstruction },
            Diagnosis::CpuBound { busy: 100.0 },
        ];
        for d in all {
            assert!(d.short().0.chars().count() <= VALUE_MOST, "{d:?}");
            assert!(d.sentence().chars().count() <= SENTENCE_MOST, "{d:?}: {}", d.sentence());
        }
        for fix in [Fix::NeuralRendering, Fix::LowerMode, Fix::RayReconstruction, Fix::Textures] {
            assert!(fix.short().chars().count() <= VALUE_MOST);
        }
        let mut s = sample();
        s.vram = usage;
        s.commit_left = Some(2 * GB - 1);
        s.render_ratio = None;
        s.ray_reconstruction = false;
        for kind in KINDS {
            for line in alert_lines(kind, &s) {
                assert!(line.chars().count() <= usize::from(ALERT_COLUMNS), "{line}");
            }
        }
    }
}
