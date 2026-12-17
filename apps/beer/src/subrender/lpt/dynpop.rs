//! `BEER_LPT_DYNAMIC_POP` (on by default; `0` turns it off): the rules of the dynamic pop, kept apart
//! from the title's memory so they can be tested.
//!
//! - **Measured weights** ([`Times`]): each render phase's processor time,
//!   a moving average by (phase id, function), measured around the worker
//!   loop's call of `subrender_exec_task`. Until a phase has been measured it
//!   weighs what the fixed table says ([`seed`]).
//! - **At a batch's start**: phases that wait on a dependency which is
//!   already met are moved too, not only those that wait on nothing; at most
//!   [`cap`] phases are moved ahead.
//! - **At each pop** ([`pick`]): a worker about to take the queue's head
//!   takes instead the heaviest phase that is ready by now, if it weighs at
//!   least [`HEAVY_US`] and more than the head, or any ready one if the head
//!   still waits on its dependency. The rest keep their order.
//!
//! The guards: only a ready phase is moved (it does not wait on what is
//! still queued), only one fewer than 60 task numbers above the lowest still
//! queued (`REACH`: it does not wait on a list handed on through 64 places),
//! never past a null (the end of the batch), and while [`cap`] tasks taken
//! out of turn are still running, the workers take the queue as it is: two
//! of eight always take the head in the game's order.
//!
//! Ported (GPL-3.0-or-later), with our window and chunk
//! reserve, a keyed table in place of their hashed slots, the cap counted
//! over both kinds of moved task, and the worker count read, not assumed.

use std::sync::atomic::{AtomicU64, Ordering};

/// A ready phase of at least this many microseconds is taken ahead of a
/// ready head that weighs less.
pub(super) const HEAVY_US: u32 = 3_000;
/// A measured time above this counts as this (a stall, not the phase).
const MOST_US: u32 = 50_000;
const SLOTS: usize = 512;
const PROBES: usize = 8;

/// How many tasks taken out of turn may run at once with `workers`
/// recording threads: two of them always take the queue as it is.
pub(super) fn cap(workers: usize) -> usize {
    workers.saturating_sub(2).max(1)
}

/// The render phases' measured times: a key (high 32 bits) and a moving
/// average in microseconds (low 32) a slot, found by open addressing.
pub(super) struct Times {
    slots: [AtomicU64; SLOTS],
}

/// A phase's key: never 0 (an empty slot).
fn key(pid: u32, fn_rva: usize) -> u32 {
    0x8000_0000 | ((((fn_rva >> 4) as u32) & 0x7F_FFFF) << 8) | (pid & 0xFF)
}

fn home(key: u32) -> usize {
    (key.wrapping_mul(0x9E37_79B9) >> 23) as usize % SLOTS
}

impl Times {
    pub(super) const fn new() -> Self {
        Self { slots: [const { AtomicU64::new(0) }; SLOTS] }
    }

    /// The phase's moving average, if measured.
    pub(super) fn get(&self, pid: u32, fn_rva: usize) -> Option<u32> {
        let k = key(pid, fn_rva);
        for p in 0..PROBES {
            let v = self.slots[(home(k) + p) % SLOTS].load(Ordering::Relaxed);
            if v == 0 {
                return None;
            }
            if (v >> 32) as u32 == k {
                return Some(v as u32);
            }
        }
        None
    }

    /// A time measured for the phase: an eighth of it goes into the average
    /// (the first is taken whole). With every slot of its probe taken by
    /// others it is dropped.
    pub(super) fn add(&self, pid: u32, fn_rva: usize, us: u32) {
        let k = key(pid, fn_rva);
        let us = us.min(MOST_US);
        for p in 0..PROBES {
            let slot = &self.slots[(home(k) + p) % SLOTS];
            let mut v = slot.load(Ordering::Relaxed);
            if v == 0 {
                match slot.compare_exchange(0, (u64::from(k) << 32) | u64::from(us), Ordering::Relaxed, Ordering::Relaxed)
                {
                    Ok(_) => return,
                    Err(now) => v = now,
                }
            }
            if (v >> 32) as u32 == k {
                let old = v as u32;
                let next = ((u64::from(old) * 7 + u64::from(us)) >> 3) as u32;
                // Two workers on the same phase at once: the last one's average stays.
                slot.store((u64::from(k) << 32) | u64::from(next), Ordering::Relaxed);
                return;
            }
        }
    }
}

/// A phase's weight before it is measured, in microseconds: the measured table
/// (phases that wait on nothing) and the heavy dependent ones the original
/// measured (76, 69).
pub(super) fn seed(pid: u32, fn_rva: usize) -> u32 {
    let w = match fn_rva {
        0x00f0_8d20 => 95,
        0x00dc_0120 => 59,
        _ => super::weight(pid, fn_rva),
    };
    u32::from(w) * 100
}

/// A queued entry as a worker about to pop sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Queued {
    /// Its number among the row's tasks; `None`: a null (the batch's end).
    pub number: Option<usize>,
    /// Whether its dependency is met (or it has none).
    pub ready: bool,
    /// Its weight in microseconds.
    pub weight: u32,
}

/// The lowest task number in the queue (nulls aside).
pub(super) fn lowest(queue: &[Queued]) -> Option<usize> {
    queue.iter().filter_map(|q| q.number).min()
}

/// Whether the entry at `j` is to be looked at: before the first null and
/// fewer than `reach` numbers above `lowest`.
pub(super) fn in_reach(queue: &[Queued], j: usize, lowest: usize, reach: usize) -> bool {
    queue[..=j].iter().all(|q| q.number.is_some())
        && queue[j].number.is_some_and(|n| n < lowest.saturating_add(reach))
}

/// Which entry a worker about to pop takes: 0 (the head, as queued) or the
/// place of a ready one behind it. The caller checks the cap first.
pub(super) fn pick(queue: &[Queued], reach: usize) -> usize {
    let Some(head) = queue.first().filter(|h| h.number.is_some()) else {
        return 0;
    };
    let Some(lowest) = lowest(queue) else {
        return 0;
    };
    match heaviest(queue, lowest, reach) {
        Some(j) if !head.ready || (queue[j].weight >= HEAVY_US && queue[j].weight > head.weight) => j,
        _ => 0,
    }
}

/// The heaviest ready entry behind the head that may be taken (weight above
/// 0, the first of equals), before the first null and in reach.
fn heaviest(queue: &[Queued], lowest: usize, reach: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (j, q) in queue.iter().enumerate().skip(1) {
        if q.number.is_none() {
            // Never past the batch's end.
            break;
        }
        if q.ready && q.weight > 0 && in_reach(queue, j, lowest, reach) && best.is_none_or(|b| q.weight > queue[b].weight)
        {
            best = Some(j);
        }
    }
    best
}

/// [`pick`] with the lighting's four-part split's producer first
/// (`BEER_SUBRENDER_A2_FIRST`): `producer` and `consumer` are where its part
/// A2 and its part B are in `queue`, if there. B waits on markers A2 passes,
/// so B taken first only holds its thread: with B at the head and A2 ready
/// behind it, A2 is taken instead; where B is the one to be taken ahead of
/// the head, A2 is; with A2 at the head and B the one, the head is.
/// Otherwise as [`pick`].
pub(super) fn pick_producer_first(
    queue: &[Queued],
    reach: usize,
    producer: Option<usize>,
    consumer: Option<usize>,
) -> usize {
    let Some(head) = queue.first().filter(|h| h.number.is_some()) else {
        return 0;
    };
    let Some(lowest) = lowest(queue) else {
        return 0;
    };
    let best = heaviest(queue, lowest, reach);
    let consumer = consumer.filter(|&c| queue.get(c).is_some_and(|q| q.ready));
    let behind = producer.filter(|&p| p > 0 && queue[p].ready && queue[p].weight > 0 && in_reach(queue, p, lowest, reach));
    if let Some(p) = behind {
        let first = head.ready && consumer == Some(0);
        let (pick, weight) = if first {
            (Some(p), queue[p].weight)
        } else if consumer.is_some() && consumer == best {
            // A2 in B's place, judged by B's weight.
            (Some(p), best.map_or(0, |b| queue[b].weight))
        } else {
            (best, best.map_or(0, |b| queue[b].weight))
        };
        return match pick {
            Some(j) if first || !head.ready || (weight >= HEAVY_US && weight > head.weight) => j,
            _ => 0,
        };
    }
    if producer == Some(0) && head.ready && consumer.is_some() && consumer == best {
        return 0;
    }
    pick(queue, reach)
}

/// At a batch's start (`BEER_SUBRENDER_A2_FIRST`): where the consumer is
/// ahead of the producer in `tasks`, the two change places; the rest keep
/// theirs. Nothing when either is missing.
pub(super) fn order_producer<T: PartialEq + Copy>(tasks: &mut [T], producer: T, consumer: T) {
    let p = tasks.iter().position(|&t| t == producer);
    let c = tasks.iter().position(|&t| t == consumer);
    if let (Some(p), Some(c)) = (p, c)
        && c < p
    {
        tasks.swap(c, p);
    }
}

/// `BEER_SUBRENDER_FAST_POP`: the largest weight of the entries behind the
/// head as one pop found them, packed with what it is valid for: the weights'
/// revision and the ring's write index (`stamp`, from bit 30), the slots the
/// pop looked at (from the head's, bits 23..30, to the first null or the
/// end, bits 16..23) and the weight (bits 0..16). A later pop of the same
/// batch whose head is inside those slots, with no weight changed and
/// nothing queued since, has only entries that pop saw behind it, so none
/// heavier than the bound; `None` where the bound does not hold for `head`.
pub(super) fn segment_prefix_bound(cached: u64, stamp: u64, head: usize) -> Option<u32> {
    if cached == 0 || cached >> 30 != stamp {
        return None;
    }
    let start = (cached >> 23) as usize & 127;
    let end = (cached >> 16) as usize & 127;
    let distance = |slot: usize| slot.wrapping_sub(start) & 127;
    (distance(head) < distance(end)).then_some((cached & 0xffff) as u32)
}

/// Whether [`pick`] keeps a ready `head` (weighing `head_weight`) where no
/// entry behind it weighs more than `bound`.
pub(super) fn head_stays(bound: u32, head_ready: bool, head_weight: u32) -> bool {
    head_ready && (bound < HEAVY_US || bound <= head_weight)
}

/// [`segment_prefix_bound`]'s packing.
pub(super) fn pack_segment(stamp: u64, start: usize, end: usize, bound: u16) -> u64 {
    stamp << 30 | ((start & 127) as u64) << 23 | ((end & 127) as u64) << 16 | u64::from(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(number: usize, ready: bool, weight: u32) -> Queued {
        Queued { number: Some(number), ready, weight }
    }
    const NULL: Queued = Queued { number: None, ready: true, weight: 0 };

    #[test]
    fn times_are_kept_by_phase_and_function() {
        let t = Times::new();
        assert_eq!(t.get(67, 0xfd2d80), None);
        t.add(67, 0xfd2d80, 10_000);
        // The original's collision: other phases 67 of other functions.
        t.add(67, 0xfc5720, 30);
        t.add(67, 0xc4b6c0, 30);
        assert_eq!(t.get(67, 0xfd2d80), Some(10_000));
        assert_eq!(t.get(67, 0xfc5720), Some(30));
        t.add(67, 0xfd2d80, 2_000);
        assert_eq!(t.get(67, 0xfd2d80), Some(9_000), "an eighth of the new time");
        t.add(1, 0x15b4aa0, 900_000);
        assert_eq!(t.get(1, 0x15b4aa0), Some(MOST_US), "a stall counts as 50 ms");
    }

    #[test]
    fn a_full_probe_drops_the_time() {
        let t = Times::new();
        // Many phases, more than the table holds: none of the kept ones is wrong.
        for f in 0..2_000usize {
            t.add((f % 97) as u32, 0x100_0000 + f * 16, f as u32 + 1);
        }
        for f in 0..2_000usize {
            if let Some(us) = t.get((f % 97) as u32, 0x100_0000 + f * 16) {
                assert_eq!(us, f as u32 + 1);
            }
        }
    }

    #[test]
    fn seeds_cover_the_heavy_dependent_phases() {
        assert_eq!(seed(78, 0x93cd10), 13_500);
        assert_eq!(seed(76, 0xf08d20), 9_500);
        assert_eq!(seed(69, 0xdc0120), 5_900);
        assert_eq!(seed(1, 0x15b4aa0), 23_000);
        assert_eq!(seed(5, 0x123450), 0);
    }

    #[test]
    fn cap_keeps_two_workers_in_order() {
        assert_eq!(cap(8), 6);
        assert_eq!(cap(6), 4);
        assert_eq!(cap(2), 1);
        assert_eq!(cap(0), 1);
    }

    #[test]
    fn a_heavy_ready_phase_goes_first_the_rest_keep_order() {
        let queue = [q(10, true, 100), q(11, false, 9_000), q(12, true, 8_000), q(13, true, 4_000), NULL];
        assert_eq!(pick(&queue, 60), 2, "the heaviest ready one, not the unready heavier one");
        // Below 3 ms: the head stays first.
        let light = [q(10, true, 100), q(11, true, 2_999), NULL];
        assert_eq!(pick(&light, 60), 0);
        // Not heavier than the head: the head.
        let heavy_head = [q(10, true, 9_000), q(11, true, 8_000)];
        assert_eq!(pick(&heavy_head, 60), 0);
    }

    #[test]
    fn the_lightings_producer_goes_before_its_consumer() {
        let mut tasks = [13, 22, 17, 12, 93];
        order_producer(&mut tasks, 12, 22);
        assert_eq!(tasks, [13, 12, 17, 22, 93]);
        // Already in order, or one missing: nothing moves.
        order_producer(&mut tasks, 12, 22);
        assert_eq!(tasks, [13, 12, 17, 22, 93]);
        order_producer(&mut tasks, 12, 27);
        assert_eq!(tasks, [13, 12, 17, 22, 93]);
    }

    #[test]
    fn a_pop_takes_the_producer_ahead_of_its_waiting_consumer() {
        // B (index 0, ready) at the head, A2 (index 2) ready behind: A2.
        let queue = [q(10, true, 7_500), q(11, true, 900), q(12, true, 6_000), NULL];
        assert_eq!(pick_producer_first(&queue, 60, Some(2), Some(0)), 2);
        assert_eq!(pick(&queue, 60), 0, "without the switch the head stays");
        // B the heaviest behind a light head: A2 goes in its place.
        let queue = [q(10, true, 500), q(11, true, 22_500), q(12, true, 6_000), NULL];
        assert_eq!(pick(&queue, 60), 1);
        assert_eq!(pick_producer_first(&queue, 60, Some(2), Some(1)), 2);
        // A2 at the head and B the one: the head (A2) is taken.
        let queue = [q(10, true, 6_000), q(11, true, 22_500), NULL];
        assert_eq!(pick(&queue, 60), 1);
        assert_eq!(pick_producer_first(&queue, 60, Some(0), Some(1)), 0);
        // A2 not ready, out of reach or past the batch's end: as `pick`.
        let queue = [q(10, true, 500), q(11, true, 22_500), q(12, false, 6_000), NULL];
        assert_eq!(pick_producer_first(&queue, 60, Some(2), Some(1)), 1);
        let queue = [q(10, true, 500), q(11, true, 22_500), NULL, q(12, true, 6_000)];
        assert_eq!(pick_producer_first(&queue, 60, Some(3), Some(1)), 1);
        let queue = [q(10, true, 500), q(11, true, 22_500), q(80, true, 6_000)];
        assert_eq!(pick_producer_first(&queue, 60, Some(2), Some(1)), 1);
        // Neither there: exactly `pick`.
        let queue = [q(10, true, 100), q(11, false, 9_000), q(12, true, 8_000), q(13, true, 4_000), NULL];
        assert_eq!(pick_producer_first(&queue, 60, None, None), pick(&queue, 60));
        // Some other heavier phase is the one: it still goes first.
        let queue = [q(10, true, 100), q(11, true, 9_000), q(12, true, 6_000), q(13, true, 7_500), NULL];
        assert_eq!(pick_producer_first(&queue, 60, Some(2), Some(3)), 1);
    }

    #[test]
    fn where_the_bound_keeps_the_head_pick_does_too() {
        // Queues from a fixed pseudo-random sequence: whenever `head_stays`
        // says so for the largest weight behind the head, `pick` takes the head.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut kept = 0;
        for _ in 0..20_000 {
            let len = 1 + next(12) as usize;
            let queue: Vec<Queued> = (0..len)
                .map(|k| if k > 0 && next(10) == 0 { NULL } else { q(10 + next(80) as usize, next(3) != 0, next(9_000) as u32) })
                .collect();
            let end = queue.iter().skip(1).position(|e| e.number.is_none()).map_or(len, |p| p + 1);
            let bound = queue[1..end].iter().map(|e| e.weight).max().unwrap_or(0);
            if queue[0].number.is_some() && head_stays(bound, queue[0].ready, queue[0].weight) {
                kept += 1;
                assert_eq!(pick(&queue, 60), 0, "{queue:?}");
            }
        }
        assert!(kept > 1_000, "the case was met {kept} times");
    }

    #[test]
    fn segment_bound_stops_at_a_wrapped_sentinel() {
        let bound = pack_segment(42, 126, 3, 2900);
        assert_eq!(bound, 42 << 30 | 126 << 23 | 3 << 16 | 2900);
        for head in [126, 127, 0, 1, 2] {
            assert_eq!(segment_prefix_bound(bound, 42, head), Some(2900));
        }
        for head in [125, 3, 4] {
            assert_eq!(segment_prefix_bound(bound, 42, head), None);
        }
        assert_eq!(segment_prefix_bound(bound, 43, 1), None, "a weight changed or a task was queued");
        assert_eq!(segment_prefix_bound(0, 0, 0), None, "none kept");
    }

    #[test]
    fn an_unready_head_is_passed_by_any_ready_phase() {
        let queue = [q(10, false, 5_000), q(11, false, 300), q(12, true, 200), q(13, true, 150)];
        assert_eq!(pick(&queue, 60), 2);
        // Nothing ready: the head (the worker waits on it as the game would).
        let none = [q(10, false, 5_000), q(11, false, 300)];
        assert_eq!(pick(&none, 60), 0);
        // Ready but weightless (never measured, not in the table): not moved.
        let weightless = [q(10, false, 5_000), q(11, true, 0)];
        assert_eq!(pick(&weightless, 60), 0);
    }

    #[test]
    fn never_past_a_null_or_out_of_reach() {
        let past_null = [q(10, false, 100), NULL, q(11, true, 9_000)];
        assert_eq!(pick(&past_null, 60), 0);
        // 70 numbers up from the lowest left: outside the window.
        let far = [q(10, true, 100), q(20, true, 200), q(80, true, 9_000)];
        assert_eq!(pick(&far, 60), 0);
        let near = [q(10, true, 100), q(20, true, 200), q(69, true, 9_000)];
        assert_eq!(pick(&near, 60), 2);
        // The lowest is counted over the whole queue, a moved one ahead of it included.
        let moved_ahead = [q(60, true, 100), q(5, true, 200), q(66, true, 9_000)];
        assert_eq!(pick(&moved_ahead, 60), 0);
        assert_eq!(pick(&[NULL, q(1, true, 9_000)], 60), 0, "a null at the head");
        assert_eq!(pick(&[], 60), 0);
    }

    /// A model of the recording threads: tasks queued in number order, a
    /// task waits at its start for its producer (an earlier task) and for
    /// an outside job, and holds its thread until every task `handoff` or
    /// more below it is done (the lists handed on through 64 places). A
    /// tick is 0.1 ms of work.
    #[derive(Clone)]
    struct Model {
        workers: usize,
        handoff: usize,
        reach: usize,
        cap: usize,
        dynamic: bool,
        /// (duration, outside job done at, producer)
        tasks: Vec<(u32, u32, Option<usize>)>,
    }

    impl Model {
        /// Ticks until every task is done; `None`: no progress for good.
        fn run(&self) -> Option<u32> {
            let n = self.tasks.len();
            let mut done = vec![false; n];
            let mut left: Vec<u32> = self.tasks.iter().map(|t| t.0).collect();
            let ready = |t: u32, i: usize, done: &[bool]| {
                self.tasks[i].1 <= t && self.tasks[i].2.is_none_or(|p| done[p])
            };
            // The batch's start: the heaviest ready ones moved (the top four, capped), as `plan`.
            let mut queue: Vec<usize> = (0..n).collect();
            let mut moved = vec![false; n];
            let mut active = 0usize;
            if self.dynamic {
                let weights: Vec<(u16, usize)> =
                    (0..n).map(|i| (if ready(0, i, &done) { (self.tasks[i].0 * 100) as u16 } else { 0 }, i)).collect();
                let mut order = vec![0usize; n];
                let mut by_weight = vec![false; n];
                assert_eq!(super::super::plan(&weights, 4.min(self.cap), self.reach, &mut order, Some(&mut by_weight)), n);
                queue = order.clone();
                for (k, &i) in order.iter().enumerate() {
                    if by_weight[k] {
                        moved[i] = true;
                        active += 1;
                    }
                }
            }
            let mut running: Vec<Option<(usize, bool)>> = vec![None; self.workers];
            let mut t = 0u32;
            let mut idle_ticks = 0;
            while done.iter().any(|d| !d) {
                let mut progressed = false;
                // Pops.
                for w in running.iter_mut().filter(|w| w.is_none()) {
                    if queue.is_empty() {
                        break;
                    }
                    let mut j = 0;
                    if self.dynamic && active < self.cap {
                        let view: Vec<Queued> = queue
                            .iter()
                            .map(|&i| q(i, ready(t, i, &done), self.tasks[i].0 * 100))
                            .collect();
                        j = pick(&view, self.reach);
                    }
                    let i = queue.remove(j);
                    // Moved at the batch's start: counted then. Moved now: counted now.
                    let out_of_turn = if std::mem::take(&mut moved[i]) {
                        true
                    } else if j > 0 {
                        active += 1;
                        true
                    } else {
                        false
                    };
                    *w = Some((i, out_of_turn));
                    progressed = true;
                }
                // Work.
                let snapshot = done.clone();
                for w in running.iter_mut() {
                    let Some((i, out_of_turn)) = *w else { continue };
                    let held = (0..i.saturating_sub(self.handoff - 1)).any(|m| !snapshot[m]);
                    if held || !ready(t, i, &snapshot) {
                        continue;
                    }
                    left[i] -= 1;
                    progressed = true;
                    if left[i] == 0 {
                        done[i] = true;
                        if out_of_turn {
                            active -= 1;
                        }
                        *w = None;
                    }
                }
                t += 1;
                let outside_pending = self.tasks.iter().any(|x| x.1 >= t);
                idle_ticks = if progressed || outside_pending { 0 } else { idle_ticks + 1 };
                if idle_ticks > 3 || t > 1_000_000 {
                    return None;
                }
            }
            Some(t)
        }
    }

    /// xorshift: the same cases every run.
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    fn case(seed: &mut u64, dynamic: bool) -> Model {
        let workers = 2 + (rng(seed) % 7) as usize;
        let n = 10 + (rng(seed) % 60) as usize;
        let tasks = (0..n)
            .map(|i| {
                let heavy = rng(seed).is_multiple_of(6);
                let dur = if heavy { 30 + rng(seed) % 120 } else { 1 + rng(seed) % 12 } as u32;
                let outside = if rng(seed).is_multiple_of(3) { (rng(seed) % 80) as u32 } else { 0 };
                let producer = (i > 0 && rng(seed).is_multiple_of(4)).then(|| (rng(seed) % i as u64) as usize);
                (dur, outside, producer)
            })
            .collect();
        Model { workers, handoff: 8, reach: 6, cap: cap(workers), dynamic, tasks }
    }

    #[test]
    fn every_task_is_done_with_the_window_and_the_cap() {
        let mut seed = 0x2545_F491_4F6C_DD1D;
        for _ in 0..400 {
            let mut fifo = case(&mut seed, false);
            assert!(fifo.run().is_some(), "the game's own order finishes");
            fifo.dynamic = true;
            assert!(fifo.run().is_some(), "the dynamic pop finishes too: {:?}", fifo.tasks);
        }
    }

    #[test]
    fn heavy_late_ready_phases_start_earlier() {
        // The original's road: the heavy dependent phases sit at the batch's end and become ready
        // soon after its start; eight workers, light work in front of them.
        let mut tasks: Vec<(u32, u32, Option<usize>)> = (0..40).map(|_| (4, 0, None)).collect();
        for _ in 0..5 {
            tasks.push((60, 2, None));
        }
        let fifo = Model { workers: 8, handoff: 64, reach: 60, cap: cap(8), dynamic: false, tasks };
        let dynamic = Model { dynamic: true, ..fifo.clone() };
        let (a, b) = (fifo.run().unwrap(), dynamic.run().unwrap());
        assert!(b < a, "dynamic {b} ticks vs as queued {a}");
    }

    #[test]
    fn without_the_window_a_moved_task_can_hold_every_worker() {
        // Two workers; tasks 10 and 11 are heavy and ready, task 0 waits on an outside job a while.
        // Taken ahead of task 0, each holds its thread until task 0 (eight or more below) is done,
        // and task 0 is still queued: no progress for good.
        let mut tasks: Vec<(u32, u32, Option<usize>)> = (0..12).map(|_| (1, 0, None)).collect();
        tasks[0] = (1, 5, None);
        tasks[10] = (50, 0, None);
        tasks[11] = (50, 0, None);
        let open = Model { workers: 2, handoff: 8, reach: usize::MAX, cap: 2, dynamic: true, tasks: tasks.clone() };
        assert_eq!(open.run(), None, "no window, no cap: stuck");
        let guarded = Model { workers: 2, handoff: 8, reach: 6, cap: cap(2), dynamic: true, tasks };
        assert!(guarded.run().is_some());
    }
}
