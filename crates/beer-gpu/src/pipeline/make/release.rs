//! Host pipelines given back while the run goes on, and made again at their
//! next ask (`BEER_PIPELINE_BY_PLACE`'s release, [`super::byplace`]).
//!
//! A pipeline's host pipeline was set once and kept for the run. The
//! release takes it back ([`Made::take`]): the pipeline stands as not queued
//! again, as one never made, and its next ask makes it again from its blob
//! on disk, as a first draw does (or the pipelines by place make it ahead
//! when the player comes back). What `super::ready` handed a draw stays
//! valid: the taken host pipeline waits in [`GRAVE`] for [`GRAVE_FRAMES`]
//! frames, past any draw that took a reference to it, and is then let go
//! through `crate::host::retire`, after the submissions running then. A
//! host list keeps its own references to the objects it records with
//! (`draw::bind`), so a list in the air never loses its pipeline.
//!
//! Never released: compute pipelines, those whose loss would last
//! ([`Pending::lasting`]), quad mask variants (one not made is drawn whole
//! with its base meanwhile), and those not made or that cannot be.
//!
//! With the release off nothing here runs: the use counters are not kept
//! ([`COUNTING`]), nothing is taken, and [`Made`] answers as the
//! `OnceLock` it replaces.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{MAKING, NOT_QUEUED, Pending, QUEUE};
use crate::pipeline::host::HostPipeline;

/// A pipeline's host pipeline once made (`None` inside: it cannot be made):
/// set once per making, taken back only by a release ([`take_back`]), whose
/// dropping waits in [`GRAVE`] past every draw that could still hold what
/// `super::ready` gave it.
pub(super) struct Made(AtomicPtr<Option<HostPipeline>>);

impl Made {
    pub(super) const fn new() -> Made {
        Made(AtomicPtr::new(std::ptr::null_mut()))
    }

    pub(super) fn get(&self) -> Option<&Option<HostPipeline>> {
        let p = self.0.load(Ordering::Acquire);
        // SAFETY: set from a leaked box and freed only by `take`'s owner,
        // after [`GRAVE`]'s delay (or at the pipeline's own drop).
        (!p.is_null()).then(|| unsafe { &*p })
    }

    /// Sets it if it is not set (as `OnceLock::set`); whether it was set.
    pub(super) fn set(&self, v: Option<HostPipeline>) -> bool {
        let b = Box::into_raw(Box::new(v));
        if self.0.compare_exchange(std::ptr::null_mut(), b, Ordering::AcqRel, Ordering::Acquire).is_err() {
            // SAFETY: ours, never shared.
            drop(unsafe { Box::from_raw(b) });
            return false;
        }
        true
    }

    fn take(&self) -> Option<Box<Option<HostPipeline>>> {
        let p = self.0.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: the box `set` leaked, taken out once by the swap.
        (!p.is_null()).then(|| unsafe { Box::from_raw(p) })
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// Whether the use counters run: the release is on ([`super::byplace`]).
pub(super) static COUNTING: AtomicBool = AtomicBool::new(false);

/// A pipeline's use, for the release: the last frame a draw or dispatch
/// asked for it and in how many frames one did; times released; whether
/// the next ask after a release is still to be counted, and how that ask
/// waits ([`Back`]).
pub(super) struct Use {
    last_used: AtomicU64,
    frames_used: AtomicU64,
    released: AtomicU64,
    back: AtomicBool,
    waits: AtomicU8,
}

impl Use {
    pub(super) const fn new() -> Use {
        Use {
            last_used: AtomicU64::new(u64::MAX),
            frames_used: AtomicU64::new(0),
            released: AtomicU64::new(0),
            back: AtomicBool::new(false),
            waits: AtomicU8::new(NO_WAIT),
        }
    }

    /// The last frame it was asked for in (`u64::MAX` never).
    pub(super) fn last_used(&self) -> u64 {
        self.last_used.load(Ordering::Relaxed)
    }

    pub(super) fn frames_used(&self) -> u64 {
        self.frames_used.load(Ordering::Relaxed)
    }

    /// Whether it was released before in this run.
    pub(super) fn released(&self) -> bool {
        self.released.load(Ordering::Relaxed) > 0
    }
}

const NO_WAIT: u8 = 0;
const WAIT_PRESSED: u8 = 1;
const WAIT_REASK: u8 = 2;

/// Why an ask waits for a released pipeline not made again yet ([`waits_back`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Back {
    /// Released under memory pressure (`byplace::pressure`).
    Pressed,
    /// Released out of range with `BEER_PIPELINE_BY_PLACE_REASK=1` (`byplace::reask`).
    Reask,
}

/// A pipeline used again after this many idle frames has its place written
/// down again ([`super::byplace`]).
pub(super) const AGAIN_FRAMES: u64 = 300;

/// At every ask (`super::ready`), while the release is on: the use
/// counters (one load a draw, a swap when the frame changed), a place
/// learned again after an idle gap, and the first ask after a release.
#[inline]
pub(super) fn used(p: &Pending, frame: u64) {
    let u = &p.place;
    if u.last_used.load(Ordering::Relaxed) != frame {
        let prev = u.last_used.swap(frame, Ordering::Relaxed);
        if prev != frame {
            u.frames_used.fetch_add(1, Ordering::Relaxed);
            if prev != u64::MAX && frame.saturating_sub(prev) >= AGAIN_FRAMES {
                super::byplace::note_again(p);
            }
        }
    }
    if u.back.load(Ordering::Relaxed) && u.back.swap(false, Ordering::Relaxed) {
        let made = p.made.get().is_some();
        let waits = waits_back(p);
        if made {
            u.waits.store(NO_WAIT, Ordering::Relaxed);
        }
        super::byplace::note_back(p, made, waits);
    }
}

/// Whether `p`, released and marked to be waited for, is to be waited for
/// at its ask (`super::ready`) within the frame's budget for such waits,
/// not the general one.
#[inline]
pub(super) fn waits_back(p: &Pending) -> Option<Back> {
    match p.place.waits.load(Ordering::Relaxed) {
        WAIT_PRESSED => Some(Back::Pressed),
        WAIT_REASK => Some(Back::Reask),
        _ => None,
    }
}

/// The ask that waited for `p` ([`waits_back`]: `back`) is through, `waited` long.
pub(super) fn back_waited(p: &Pending, back: Back, waited: Duration) {
    let made = matches!(p.made.get(), Some(Some(_)));
    if made {
        p.place.waits.store(NO_WAIT, Ordering::Relaxed);
    }
    super::byplace::back_waited(back, waited, made);
}

/// Pipelines a draw or dispatch has asked for, in the order first asked
/// ([`first_ask`]): what the release looks at. Never longer than the
/// pipelines the title created ([`asked`]).
static ASKED: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// A draw or dispatch asked for `p` the first time in the run (`super::ready`).
pub(super) fn first_ask(p: &Arc<Pending>) {
    if COUNTING.load(Ordering::Relaxed) && !p.computes() && p.base.is_none() {
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).push(p.clone());
    }
}

/// How many pipelines [`ASKED`] holds.
pub(super) fn asked() -> usize {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Released host pipelines with the frame of their release: dropped
/// (through `crate::host::retire`) once [`GRAVE_FRAMES`] have begun since,
/// past any draw that took one from `ready` before. At most [`GRAVE_CAP`]:
/// a release stops while it is full ([`grave_full`]).
static GRAVE: Mutex<VecDeque<(u64, Graved)>> = Mutex::new(VecDeque::new());
pub(super) const GRAVE_FRAMES: u64 = 300;
pub(super) const GRAVE_CAP: usize = 8192;

struct Graved(#[allow(dead_code)] Box<Option<HostPipeline>>);
// SAFETY: D3D12 objects are free-threaded (as `Pending`'s).
unsafe impl Send for Graved {}

/// Released host pipelines not let go yet ([`GRAVE`]).
pub(super) fn graved() -> usize {
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Whether [`GRAVE`] is full: nothing more is released until it drains.
pub(super) fn grave_full() -> bool {
    graved() >= GRAVE_CAP
}

/// Lets go of the released host pipelines [`GRAVE_FRAMES`] old (frame `now`).
pub(super) fn bury(now: u64) {
    let ripe: Vec<Graved> = {
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut ripe = Vec::new();
        while grave.front().is_some_and(|(at, _)| now.saturating_sub(*at) >= GRAVE_FRAMES) {
            if let Some((_, g)) = grave.pop_front() {
                ripe.push(g);
            }
        }
        ripe
    };
    for g in ripe {
        crate::host::retire(g);
    }
}

/// How a pipeline's next ask waits once it is released ([`take_back`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mark {
    /// Within the frame's budget, as any first draw.
    None,
    Pressed,
    Reask,
}

/// Takes `p`'s host pipeline back (made and kept: `MAKING`, no worker or
/// title thread has it) into [`GRAVE`]: it stands as not queued again and
/// its next ask makes it again from its blob. `mark` is set before it is
/// taken, so an ask between the two finds it made or waits for it. Whether
/// it was taken.
fn take_back(p: &Pending, frame: u64, mark: Mark) -> bool {
    let waits = match mark {
        Mark::None => NO_WAIT,
        Mark::Pressed => WAIT_PRESSED,
        Mark::Reask => WAIT_REASK,
    };
    let was = p.place.waits.swap(waits, Ordering::Relaxed);
    let taken = {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        // Made and kept stands as MAKING (no worker or title thread has it then).
        if p.queue_state.load(Ordering::Relaxed) != MAKING || p.made.get().is_none() {
            None
        } else {
            let taken = p.made.take();
            p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            p.place.back.store(true, Ordering::Relaxed);
            // Made once: its blob is on disk now; the title's creation of it
            // queues it no more (`super::queue`), its next ask does.
            p.warmed.store(true, Ordering::Relaxed);
            taken
        }
    };
    let Some(taken) = taken else {
        p.place.waits.store(was, Ordering::Relaxed);
        return false;
    };
    p.place.released.fetch_add(1, Ordering::Relaxed);
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, Graved(taken)));
    true
}

/// Whether `p` may be released at all: a graphics pipeline made and held,
/// whose loss would not last, and not a quad mask variant.
fn releasable(p: &Pending) -> bool {
    matches!(p.made.get(), Some(Some(_))) && !p.computes() && !p.lasting() && p.base.is_none()
}

/// The out-of-range release: the host pipelines of graphics pipelines
/// asked for and idle for `idle_frames` or more that `keep` does not keep,
/// at most `max`. `wait` (`BEER_PIPELINE_BY_PLACE_REASK`): each is marked so
/// that its next ask waits for it ([`waits_back`]). Returns the keys.
pub(super) fn release_idle(keep: &mut dyn FnMut(&Pending) -> bool, idle_frames: u64, wait: bool, max: usize) -> Vec<String> {
    let frame = crate::frame::current();
    let asked: Vec<Arc<Pending>> = ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut released = Vec::new();
    for p in &asked {
        if released.len() >= max {
            break;
        }
        if !releasable(p) {
            continue;
        }
        let last = p.place.last_used();
        if last == u64::MAX || frame.saturating_sub(last) < idle_frames || keep(p) {
            continue;
        }
        if take_back(p, frame, if wait { Mark::Reask } else { Mark::None }) {
            released.push(p.key.clone());
        }
    }
    released
}

/// The candidates [`release_oldest`] takes: of `cands` (the frame each was
/// last used in, and whether it is kept), the indices of those not kept and
/// last used in frame `cutoff` or before, oldest first, at most `max`.
pub(super) fn pick_oldest(cands: &[(u64, bool)], cutoff: u64, max: usize) -> Vec<usize> {
    let mut picked: Vec<usize> = (0..cands.len())
        .filter(|&i| {
            let (last, kept) = cands[i];
            !kept && last != u64::MAX && last <= cutoff
        })
        .collect();
    picked.sort_by_key(|&i| cands[i].0);
    picked.truncate(max);
    picked
}

/// The release under memory pressure (`byplace::pressure`): the host
/// pipelines of graphics pipelines last used in frame `cutoff` or before
/// that `keep` does not keep, oldest first, at most `max`, taken back as
/// [`release_idle`] does. Each is marked so that its next ask waits for it
/// to be made again from its blob ([`waits_back`]). Returns the keys.
pub(super) fn release_oldest(keep: &mut dyn FnMut(&Pending) -> bool, cutoff: u64, max: usize) -> Vec<String> {
    let frame = crate::frame::current();
    let asked: Vec<Arc<Pending>> = ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let idle: Vec<&Arc<Pending>> = asked
        .iter()
        .filter(|p| releasable(p) && p.place.last_used() != u64::MAX && p.place.last_used() <= cutoff)
        .collect();
    let cands: Vec<(u64, bool)> = idle.iter().map(|p| (p.place.last_used(), keep(p))).collect();
    let mut released = Vec::new();
    for i in pick_oldest(&cands, cutoff, max) {
        if take_back(idle[i], frame, Mark::Pressed) {
            released.push(idle[i].key.clone());
        }
    }
    released
}

/// What [`drop_ahead`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Dropped {
    /// Released: it was made ahead and never asked for.
    Released,
    /// Asked for (the out-of-range release looks after it now), or not
    /// made ahead by this module: left as it is.
    NotOurs,
    /// Not made (or being made): nothing held.
    NotMade,
}

/// Drops a pipeline made ahead by place that no draw has asked for (out of
/// range now): released through [`GRAVE`], and out of the held count
/// `held` (whichever of this and its first ask comes first takes it out,
/// `byplace`'s `settle_ask`).
pub(super) fn drop_ahead(p: &Pending, held: &AtomicU64) -> Dropped {
    if p.computes() || p.asked.load(Ordering::SeqCst) != u64::MAX || !p.by_place.load(Ordering::SeqCst) {
        return Dropped::NotOurs;
    }
    if !matches!(p.made.get(), Some(Some(_))) {
        return Dropped::NotMade;
    }
    if !take_back(p, crate::frame::current(), Mark::None) {
        return Dropped::NotMade;
    }
    // Asked for meanwhile: the ask's `settle_ask` took it out of `held`, and
    // the ask makes it again if it found it taken.
    if p.by_place.swap(false, Ordering::SeqCst) {
        held.fetch_sub(1, Ordering::Relaxed);
    }
    // A pipeline dropped before any ask: not a return of a released one.
    if p.asked.load(Ordering::SeqCst) == u64::MAX {
        p.place.back.store(false, Ordering::Relaxed);
    }
    Dropped::Released
}

#[cfg(test)]
mod tests {
    use super::super::{Queue, REQUESTED};
    use super::*;

    #[test]
    fn made_is_set_once_and_taken_back() {
        let m = Made::new();
        assert!(m.get().is_none());
        assert!(m.set(None));
        assert!(matches!(m.get(), Some(None)));
        assert!(!m.set(None), "set once, as a OnceLock");
        assert!(m.take().is_some());
        assert!(m.get().is_none());
        assert!(m.take().is_none());
    }

    #[test]
    fn the_pressure_release_takes_the_oldest_unkept_first_in_a_batch() {
        // (last used frame, kept)
        let cands = [(500, false), (100, false), (300, true), (200, false), (u64::MAX, false), (900, false)];
        assert_eq!(pick_oldest(&cands, 600, 10), vec![1, 3, 0], "oldest first; kept, never used and too recent left");
        assert_eq!(pick_oldest(&cands, 600, 2), vec![1, 3], "at most the batch");
        assert_eq!(pick_oldest(&cands, 600, 0), Vec::<usize>::new());
        assert_eq!(pick_oldest(&cands, 50, 10), Vec::<usize>::new(), "nothing idle long enough");
        assert_eq!(pick_oldest(&cands, 1000, 10), vec![1, 3, 0, 5]);
    }

    /// A pipeline released is not made, stands as not queued, and its next
    /// ask queues it ahead of the rest and makes it again (here a stand-in
    /// for the host pipeline: one that cannot be made, `None`); the grave
    /// lets the released one go once its frames have passed, and is empty
    /// again.
    #[test]
    fn a_released_pipeline_is_made_again_at_its_next_ask() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        // Made and kept, as a worker leaves it, and asked for in frame 10.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(p.made.set(None));
        p.asked.store(10, Ordering::Relaxed);
        let before = graved();
        assert!(take_back(&p, 1_000_000, Mark::Reask));
        assert!(p.made.get().is_none(), "taken back");
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(p.warmed.load(Ordering::Relaxed), "the title's creation queues it no more");
        assert!(p.place.released());
        assert_eq!(waits_back(&p), Some(Back::Reask), "its next ask waits for it");
        assert!(graved() > before);
        assert!(!take_back(&p, 1_000_000, Mark::None), "once: nothing left to take");
        // The next ask: queued ahead of the rest, taken by a worker, made.
        let mut q = Queue::new();
        assert_eq!(q.push(&p, REQUESTED), Some(true), "queued again, counted as new");
        let popped = q.pop(0).expect("the asked one");
        assert!(Arc::ptr_eq(&popped, &p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        p.make_with(|p| {
            p.made.set(None);
        });
        assert!(p.made.get().is_some(), "made again");
        // Its blob made, it may be released again later.
        assert!(take_back(&p, 1_000_001, Mark::None));
        assert_eq!(waits_back(&p), None);
        // The grave lets both go once their frames have passed: empty again
        // (other tests' entries are as old).
        bury(1_000_001 + GRAVE_FRAMES);
        assert_eq!(graved(), 0);
    }

    /// One not made, or being made by a worker, is never taken back.
    #[test]
    fn only_a_made_and_kept_pipeline_is_taken_back() {
        let p = Pending::new(Vec::new(), None);
        assert!(!take_back(&p, 5, Mark::Pressed), "not made");
        assert_eq!(waits_back(&p), None, "its mark put back");
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        assert!(p.made.set(None));
        assert!(!take_back(&p, 5, Mark::None), "not MAKING: a worker or title thread has it");
        assert!(p.made.get().is_some());
    }

    /// Made ahead and never asked for, dropped once: out of the held count,
    /// whoever comes first.
    #[test]
    fn a_dropped_ahead_pipeline_leaves_the_held_count() {
        let held = AtomicU64::new(1);
        let p = Pending::new(Vec::new(), None);
        p.by_place.store(true, Ordering::SeqCst);
        assert_eq!(drop_ahead(&p, &held), Dropped::NotMade);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(p.made.set(None));
        // (`Some(None)` cannot be made: not one made ahead.)
        assert_eq!(drop_ahead(&p, &held), Dropped::NotMade);
        assert_eq!(held.load(Ordering::Relaxed), 1);
        let q = Pending::new(Vec::new(), None);
        q.asked.store(3, Ordering::SeqCst);
        q.by_place.store(true, Ordering::SeqCst);
        assert_eq!(drop_ahead(&q, &held), Dropped::NotOurs, "asked for");
    }
}
