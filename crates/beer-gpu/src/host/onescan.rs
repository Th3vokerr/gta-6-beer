//! `BEER_SUBMIT_ONE_SCAN=1` (off): a submission's recorded steps are read
//! once, into [`SubmitCopies`], instead of once by each of the checks that
//! need them. The card planner, the check whether flights in the air block
//! the submission (and the waits on it), the write-watch asking's spans,
//! the check for refreshes stale under the flights' writes and the
//! ranges shaders declare all use that one pass. A submission of many
//! lists walked their steps four to six times, each a pointer chase per
//! step under the submission lock.
//!
//! Two fixes ride with it: a fill a repeated list shares, which one
//! occurrence must do on the CPU, waits before the first occurrence
//! ([`plan_cpu_fill`]); and a refresh's stale check sees writes that are
//! pending only once the planner has run.

use super::*;

/// Whether the one-pass reading is on (`BEER_SUBMIT_ONE_SCAN=1`).
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_SUBMIT_ONE_SCAN").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("submissions: steps read in one pass (BEER_SUBMIT_ONE_SCAN=1)");
        }
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardKind {
    Copy,
    Fill,
    Refresh,
    Read, // HostRead or Exact, neither of which can be planned.
    GpuWrite,
    Run,
}

/// Compact view of a recorded step, shared by the card planner and every
/// flight check. The address identifies a plan entry, never a borrowed Step.
#[derive(Clone, Copy, Debug)]
pub(super) struct CardStep {
    list: usize,
    step_idx: usize,
    at: usize,
    kind: CardKind,
    from: usize,
    to: usize,
    src: usize,
    shadow_ptr: usize,
}

impl CardStep {
    pub(super) fn of(list: usize, step_idx: usize, step: &Step) -> Option<Self> {
        use std::sync::Arc;
        let item = |kind, from, len, src, shadow_ptr| Self {
            list, step_idx, at: step as *const Step as usize, kind, from, to: from + len, src, shadow_ptr,
        };
        Some(match step {
            &Step::Copy(dst, src, len, _) => item(CardKind::Copy, dst, len, src, 0),
            &Step::Fill(dst, src, len, _) => item(CardKind::Fill, src, len, dst, 0),
            Step::Refresh(shadow, address, len, _) => item(CardKind::Refresh, *address, *len, 0, Arc::as_ptr(shadow) as usize),
            Step::Exact(shadow, address, len, _) => item(CardKind::Read, *address, *len, 0, Arc::as_ptr(shadow) as usize),
            &Step::HostRead(src, len, _) => item(CardKind::Read, src, len, 0, 0),
            Step::GpuWrite(shadow, address, len) => item(CardKind::GpuWrite, *address, *len, 0, Arc::as_ptr(shadow) as usize),
            Step::Run(_) => item(CardKind::Run, 0, 0, 0, 0),
            Step::Host(_) => return None,
        })
    }
}

/// The write-watch asking covers plain refreshes and planned sources.
/// The stale check covers plain and exact refreshes only, in first-seen
/// order because all copies share a finite merge budget.
pub(super) struct RefreshSpan {
    pub(super) shadow: std::sync::Arc<crate::shadow::Shadow>,
    pub(super) ask: (usize, usize),
    stale: (usize, usize),
}

#[derive(Default)]
pub(super) struct SubmitCopies {
    pub(super) items: Vec<CardStep>,
    pub(super) has_run: bool,
    // (list, from, to) for each shadow. Keep disjoint shader writes separate.
    gpu_writes: FastMap<usize, Vec<(usize, usize, usize)>>,
    pub(super) written: Vec<(usize, usize)>,
    pub(super) by_copy: Vec<(usize, usize, usize)>,
    pub(super) spans: Vec<RefreshSpan>,
    by_shadow: FastMap<usize, usize>,
    // (list occurrence, step index), retaining repeated lists and the
    // insertion point of each list's dynamically generated card writes.
    pub(super) writes: Vec<(usize, usize)>,
    /// Each list's number of steps when gathered: a list whose steps
    /// changed since is read again whole by [`declared_writes_at`].
    lens: Vec<usize>,
}

impl SubmitCopies {
    pub(super) fn span(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> &mut RefreshSpan {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let index = self.by_shadow.entry(key).or_insert_with(|| {
            self.spans.push(RefreshSpan {
                shadow: shadow.clone(),
                ask: (usize::MAX, 0),
                stale: (usize::MAX, 0),
            });
            self.spans.len() - 1
        });
        &mut self.spans[*index]
    }

    pub(super) fn gather(&mut self, list: usize, steps: &[Step]) {
        if self.lens.len() <= list {
            self.lens.resize(list + 1, usize::MAX);
        }
        self.lens[list] = steps.len();
        let checking = !self.written.is_empty();
        for (i, step) in steps.iter().enumerate() {
            if checking && let Some(item) = CardStep::of(list, i, step) {
                match item.kind {
                    CardKind::Run => self.has_run = true,
                    CardKind::GpuWrite => {
                        self.gpu_writes.entry(item.shadow_ptr).or_default().push((list, item.from, item.to));
                    }
                    _ => {}
                }
                self.items.push(item);
            }
            match step {
                Step::Refresh(shadow, a, len, _) | Step::Exact(shadow, a, len, _) => {
                    let span = self.span(shadow);
                    let b = *a + *len;
                    span.stale = (span.stale.0.min(*a), span.stale.1.max(b));
                    if matches!(step, Step::Refresh(..)) {
                        span.ask = (span.ask.0.min(*a), span.ask.1.max(b));
                    }
                }
                Step::GpuWrite(..) => self.writes.push((list, i)),
                _ => {}
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.items.clear();
        self.has_run = false;
        self.gpu_writes.reuse();
        self.written.clear();
        self.by_copy.clear();
        self.spans.clear();
        self.by_shadow.reuse();
        self.writes.clear();
        self.lens.clear();
    }

    pub(super) fn snapshot(&mut self, line: &Line) {
        self.written.clone_from(&line.written);
        self.by_copy.clone_from(&line.by_copy);
    }
}

/// Snapshot the flights once for planning and the initial block check.
/// Only the relay can change the line under the submission lock, by
/// landing writes. Wait predicates and post-watch checks use the live line.
pub(super) fn prepare_copies(runs: &[&HostList], late: bool, copies: &mut SubmitCopies) {
    use std::sync::Arc;
    PLANNED.with(|p| p.borrow_mut().clear());
    let planning = late && (copy_late() || refresh_late() || fill_late());
    let mut owners = FastMap::default();
    if late {
        let line = line();
        copies.snapshot(&line);
        if planning && !copies.written.is_empty() {
            for item in &line.line {
                if let Late::Run(flight) = item {
                    // Closed ranges count as the copy's they came from.
                    for shadow in flight.back.iter().map(|(s, _)| s).chain(flight.closed.iter().map(|(_, _, from)| from)) {
                        owners.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| shadow.clone());
                    }
                }
            }
        }
    }
    for (i, list) in runs.iter().enumerate() {
        copies.gather(i, &list.deferred().copies);
    }
    if planning && !copies.has_run && !copies.items.is_empty() {
        plan(runs, copies, &owners);
    }
}

/// Repeated lists share one step address and one upload destination. If
/// any occurrence needs the CPU, wait before the first one. Under the
/// submission lock the relay can only remove outstanding writes.
pub(super) fn plan_cpu_fill(plan: &mut std::collections::HashMap<usize, Planned>, step: &CardStep) {
    let entry = plan.entry(step.at).or_insert(Planned::Wait(step.list, step.from, step.to));
    if let Planned::Fill(.., first, from, to) = *entry {
        *entry = Planned::Wait(first, from, to);
    }
}

/// Which steps the card can do in queue order instead of settling the flights.
pub(super) fn plan(
    runs: &[&HostList],
    copies: &SubmitCopies,
    owners: &FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
) {
    let _zone = beer_tracy::zone!("plan_card_order (one scan)");
    use std::sync::Arc;
    let SubmitCopies { items, written, by_copy, gpu_writes, .. } = copies;
    let card = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let any_written = |from: usize, to: usize| touches(written, from, to);
    let shaders_write = |copy: usize, before_list: usize, from: usize, to: usize| {
        gpu_writes.get(&copy).is_some_and(|w| w.iter().any(|&(l, a, b)| l < before_list && a < to && from < b))
    };
    if fill_late() {
        let met = items.iter().filter(|t| t.kind == CardKind::Fill && any_written(t.from, t.to)).count();
        FILL_LATE[3].fetch_add(met as u64, Ordering::Relaxed);
    }
    let one_owner = |from: usize, to: usize| -> Option<usize> {
        let mut owners = by_copy.iter().filter(|&&(_, a, b)| a < to && from < b).map(|&(o, _, _)| o);
        let first = owners.next()?;
        owners.all(|o| o == first).then_some(first)
    };
    // (Not the fed heap: the layer puts no copy of its own into it.)
    let usable = |c: &crate::shadow::Shadow, from: usize, len: usize| {
        !c.writes_stay() && c.offset_in(from as u64).is_some() && c.left(from as u64) >= len as u64
    };
    let key = |c: &Arc<crate::shadow::Shadow>| Arc::as_ptr(c) as usize;
    let mut plan = PLANNED.take();
    // The buffers the card copies read and write: one list does them all,
    // and a buffer is not both (each stays in one state there).
    let mut reads: Vec<usize> = Vec::new();
    let mut writes: Vec<usize> = Vec::new();
    fn take(reads: &mut Vec<usize>, writes: &mut Vec<usize>, from: &[usize], to: usize) -> bool {
        if from.iter().any(|f| writes.contains(f) || *f == to) || reads.contains(&to) {
            return false;
        }
        reads.extend(from.iter().copied());
        writes.push(to);
        true
    }
    for (n, t) in items.iter().enumerate() {
        match t.kind {
            CardKind::Fill if fill_late() => {
                let (src, len, dst) = (t.from, t.to - t.from, t.src);
                if !any_written(src, src + len) {
                    continue;
                }
                if let Some(owner) = one_owner(src, src + len)
                    && let Some(shadow) = crate::shadow::find(src as u64, len as u64)
                    && key(&shadow) == owner
                    && usable(&shadow, src, len)
                    && let Some(from) = shadow.offset_in(src as u64)
                    && let Some((chunk, at)) = runs[t.list].fill_chunk(dst, len)
                    // The prelude runs after the submission's lists before
                    // this one: none of them may write the bytes (the fill
                    // on the CPU takes them as they were before all lists).
                    && !shaders_write(owner, t.list, src, src + len)
                {
                    // Preserve an earlier CPU wait or the first list index
                    // in case recheck_plan moves this fill back to the CPU.
                    plan.entry(t.at).or_insert(Planned::Fill(shadow, chunk, at, from, t.list, src, src + len));
                } else {
                    plan_cpu_fill(&mut plan, t);
                }
            }
            CardKind::Copy if copy_late() && card => {
                let (dst, src, len) = (t.from, t.src, t.to - t.from);
                if !any_written(src, src + len) && !any_written(dst, dst + len) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    if touches(written, dst, dst + len) {
                        return Err("flights write its destination");
                    }
                    let source = crate::shadow::find(src as u64, len as u64).ok_or("no host copy of its source")?;
                    let dest = crate::shadow::find(dst as u64, len as u64).ok_or("no host copy of its destination")?;
                    if !usable(&source, src, len) || !usable(&dest, dst, len) || key(&source) == key(&dest) {
                        return Err("the fed heap's copy, too short, or the same copy");
                    }
                    if by_copy.iter().any(|&(o, a, b)| a < src + len && src < b && o != key(&source)) {
                        return Err("another copy's shaders write its source");
                    }
                    // The other steps over the destination's bytes. One before
                    // the copy that reads them reads title memory as it was
                    // before the copy, as on the CPU (title memory is not
                    // written now). A refresh after it of another copy that
                    // holds them gets them from the source on the card too
                    // (the copy on the CPU would have put them into title
                    // memory before that refresh read it); anything else
                    // after it that reads them, and anything that writes
                    // them, keeps the settle.
                    let mut extra: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                    for (m, u) in items.iter().enumerate() {
                        if m == n {
                            continue;
                        }
                        if m > n && u.kind == CardKind::Copy && u.src < dst + len && dst < u.src + (u.to - u.from) {
                            return Err("another title buffer copy after it reads its destination");
                        }
                        if !(u.from < dst + len && dst < u.to) {
                            continue;
                        }
                        match (u.kind, u.shadow_ptr) {
                            (CardKind::Refresh | CardKind::GpuWrite, c_ptr) if c_ptr != 0 && c_ptr == key(&dest) => {}
                            // (Not a fill the plan may take to the card: that
                            // reads a copy's buffer after the card copies.)
                            (CardKind::Fill, _) if m < n && !(fill_late() && any_written(u.from, u.to)) => {}
                            (CardKind::Refresh | CardKind::Read, _) if m < n => {}
                            (CardKind::Refresh, c_ptr) if c_ptr != 0 => {
                                if c_ptr == key(&source) {
                                    return Err("its source's copy holds its destination's bytes");
                                }
                                if extra.iter().any(|e| key(&e.0) == c_ptr) {
                                    continue;
                                }
                                let Some(c) = clone_step_shadow(runs, u.list, u.step_idx) else {
                                    return Err("another step of the submission touches its destination");
                                };
                                // All the destination's bytes the copy holds.
                                let (start, n) = c.span();
                                let (a, b) = (dst.max(start as usize), (dst + len).min((start + n) as usize));
                                if a >= b || !usable(&c, a, b - a) {
                                    return Err("another copy over its destination is the fed heap's, or too short");
                                }
                                extra.push((c, a, b));
                            }
                            (CardKind::GpuWrite, _) => return Err("another copy's shaders write its destination in this submission"),
                            (CardKind::Copy, _) => return Err("another title buffer copy writes its destination"),
                            (CardKind::Fill, _) => return Err("a fill after it reads its destination"),
                            (CardKind::Read, _) => return Err("a texture, a read on the CPU or an exact refresh after it reads its destination"),
                            _ => return Err("another step of the submission touches its destination"),
                        }
                    }
                    // One list does the card copies: the source is read
                    // there, each destination written, none both.
                    let tos: Vec<usize> = std::iter::once(key(&dest)).chain(extra.iter().map(|e| key(&e.0))).collect();
                    if tos.iter().any(|&to| to == key(&source) || reads.contains(&to)) || writes.contains(&key(&source)) {
                        return Err("its copies meet another card copy of the list");
                    }
                    for &to in &tos {
                        take(&mut reads, &mut writes, &[key(&source)], to);
                    }
                    Ok(Planned::Copy(source, dest, src, len, extra))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_copy(runs[t.list], dst, src, len, by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            CardKind::Refresh if refresh_late() && card => {
                if t.shadow_ptr == 0 {
                    continue;
                }
                let (from, to) = (t.from, t.to);
                let mine = t.shadow_ptr;
                if !touches_other(written, by_copy, mine, from, to) {
                    continue;
                }
                let Some(copy) = clone_step_shadow(runs, t.list, t.step_idx) else {
                    continue;
                };
                let why: Result<Planned, &str> = (|| {
                    // Any host copy: in the card's memory (the CPU's side
                    // stays as the refresh leaves it), or one the card reads
                    // where the CPU writes it (a window in the PC's memory or
                    // mapped from the card's): either way the bytes are
                    // closed to its refreshes until this flight lands, so the
                    // CPU writes nothing there that the card copy wrote.
                    let mut pieces = Vec::new();
                    let mut sources = Vec::new();
                    for &(o, a, b) in by_copy.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                        let (a, b) = (a.max(from), b.min(to));
                        if o == 0 {
                            return Err("a read-back writes those bytes");
                        }
                        if by_copy.iter().any(|&(p, c, d)| p != o && c < b && a < d) {
                            return Err("two copies' shaders write the same bytes");
                        }
                        let source = owners.get(&o).cloned().ok_or("the writing flight is being landed")?;
                        if !usable(&source, a, b - a) || !usable(&copy, a, b - a) {
                            return Err("the fed heap's copy, or too short");
                        }
                        if shaders_write(mine, usize::MAX, a, b) {
                            return Err("its own shaders write those bytes in this submission");
                        }
                        sources.push(o);
                        pieces.push((source, a, b));
                    }
                    if !take(&mut reads, &mut writes, &sources, mine) {
                        return Err("its copies meet another card copy of the list");
                    }
                    Ok(Planned::Refresh(pieces))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_refresh(&copy, from, to, by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[5].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
    PLANNED.set(plan);
}

/// A run may touch any title memory, so it outranks even an earlier
/// blocking read. Otherwise preserve the first read's diagnostic category.
pub(super) fn blocked_by_items_in(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    items: &[CardStep],
    planned: &std::collections::HashMap<usize, Planned>,
) -> Option<(usize, Option<usize>)> {
    if written.is_empty() {
        return None;
    }
    let mut read = None;
    for t in items {
        if t.kind == CardKind::Run {
            return Some((WHY_RUN, None));
        }
        if read.is_some() {
            continue;
        }
        let on_card = || !planned.is_empty() && planned.contains_key(&t.at);
        let overlaps = || touches(written, t.from, t.to);
        read = match t.kind {
            CardKind::Copy if !on_card() && (touches(written, t.src, t.src + (t.to - t.from)) || overlaps()) => Some(15),
            CardKind::Fill if !on_card() && overlaps() => Some(16),
            CardKind::Read if t.shadow_ptr == 0 => overlaps().then_some(16),
            CardKind::Read | CardKind::Refresh if (t.kind == CardKind::Read || !on_card())
                && touches_other(written, by_copy, t.shadow_ptr, t.from, t.to) => Some(17),
            _ => None,
        };
    }
    read.map(|stat| (WHY_READ, Some(stat)))
}

pub(super) fn blocked_by_items(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    items: &[CardStep],
    count: bool,
) -> Option<usize> {
    let (why, stat) = PLANNED.with(|p| blocked_by_items_in(written, by_copy, items, &p.borrow()))?;
    if count && let Some(slot) = stat {
        LATE_STATS[slot].fetch_add(1, Ordering::Relaxed);
    }
    Some(why)
}

pub(super) fn late_blocked_items(copies: &SubmitCopies) -> Option<usize> {
    let _zone = beer_tracy::zone!("late_blocked (one scan)");
    blocked_by_items(&copies.written, &copies.by_copy, &copies.items, true)
}

/// Pending writes can land between planning and the write-watch asking.
/// Check them here, after any wait, using the original merge budget.
pub(super) fn stale_under(spans: &[RefreshSpan]) -> bool {
    let mut runs_left = 512;
    spans.iter().any(|span| {
        let (from, to) = span.stale;
        from <= to && span.shadow.writes_pending() && span.shadow.merge_under_writes(from, to - from, &mut runs_left)
    })
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
pub(super) fn declared_writes_at(runs: &[&HostList], copies: &SubmitCopies) -> Vec<Declared> {
    let (writes, lens) = (&copies.writes, &copies.lens);
    let mut back: Vec<Declared> = Vec::new();
    let mut by_shadow: FastMap<usize, usize> = FastMap::default();
    let mut add = |shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize| {
        push_declared_range(
            &mut back,
            &mut by_shadow,
            std::sync::Arc::as_ptr(shadow) as usize,
            || shadow.clone(),
            (address, address + len),
        );
    };
    let mut writes = writes.iter().copied().peekable();
    for (i, list) in runs.iter().enumerate() {
        if writes.peek().is_some_and(|&(list, _)| list == i) {
            let deferred = list.deferred();
            // The steps noted when gathered, if the list still has them;
            // else (not expected under the submission lock) all of its
            // steps, as without the switch.
            let same = lens.get(i).is_some_and(|&n| n == deferred.copies.len())
                && writes
                    .clone()
                    .take_while(|&(list, _)| list == i)
                    .all(|(_, index)| matches!(deferred.copies.get(index), Some(Step::GpuWrite(..))));
            while let Some((_, index)) = writes.next_if(|&(list, _)| list == i) {
                if same && let Some(Step::GpuWrite(shadow, address, len)) = deferred.copies.get(index) {
                    add(shadow, *address, *len);
                }
            }
            if !same {
                for step in &deferred.copies {
                    if let Step::GpuWrite(shadow, address, len) = step {
                        add(shadow, *address, *len);
                    }
                }
            }
        }
        // What the list's card copies write ([`copy_late`]).
        if list.has_dirty(DIRTY_CARD_DECLARED) {
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(shadow, *address, *len);
            }
        }
    }
    back
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn repeated_list_waits_before_its_first_cpu_fill() {
        let steps = [Step::Fill(80, 12, 8, StepFrom::FillTable)];
        let mut copies = SubmitCopies::default();
        copies.written.push((16, 24));
        copies.gather(1, &steps);
        copies.gather(3, &steps);
        let mut plan = HashMap::new();
        for step in &copies.items {
            plan_cpu_fill(&mut plan, step);
        }
        // Both occurrences bypass the initial settle, so the shared wait
        // must cover the overlapping bytes before list 1 reads them.
        assert_eq!(blocked_by_items_in(&copies.written, &[], &copies.items, &plan), None);
        assert_eq!(plan.len(), 1);
        assert!(matches!(plan.get(&copies.items[0].at), Some(Planned::Wait(1, 12, 20))));
    }

    #[test]
    fn gathered_steps_match_recorded_order_and_blocking_across_repeated_lists() {
        let first = [
            Step::Host(Box::new(|| {})),
            Step::Copy(40, 10, 4, StepFrom::CopyRegion),
            Step::Fill(80, 12, 8, StepFrom::FillTable),
        ];
        let second = [Step::HostRead(42, 8, Box::new(|| {})), Step::Copy(20, 50, 2, StepFrom::CopyResource)];
        let run = [Step::Run(Box::new(|| {}))];
        let lists = [&first[..], &second[..], &first[..], &run[..]];
        let mut copies = SubmitCopies::default();
        for with_run in [false, true] {
            let lists = &lists[..if with_run { 4 } else { 3 }];
            copies.written.push((0, 64));
            for (i, steps) in lists.iter().enumerate() {
                copies.gather(i, steps);
            }
            let expected: Vec<_> = lists
                .iter()
                .enumerate()
                .flat_map(|(list, steps)| {
                    steps.iter().enumerate().filter_map(move |(i, step)| {
                        (!matches!(step, Step::Host(_))).then_some((list, i, step as *const Step as usize))
                    })
                })
                .collect();
            assert_eq!(copies.items.iter().map(|t| (t.list, t.step_idx, t.at)).collect::<Vec<_>>(), expected);
            assert_eq!(copies.has_run, with_run);

            for mask in 0..8 {
                let mut planned = HashMap::new();
                for (i, step) in [&first[1], &first[2], &second[1]].into_iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        planned.insert(step as *const Step as usize, Planned::Wait(0, 0, 1));
                    }
                }
                for address in 0..64 {
                    let written = [(address, address + 1)];
                    // Reference: walk the original lists directly, taking the
                    // first conflicting read unless a later Run overrides it.
                    let mut expected = None;
                    for step in lists.iter().flat_map(|steps| steps.iter()) {
                        let hit = |a: usize, len: usize| (a..a + len).contains(&address);
                        let on_card = planned.contains_key(&(step as *const Step as usize));
                        match *step {
                            Step::Run(_) => expected = Some((WHY_RUN, None)),
                            Step::Copy(dst, src, len, _) if !on_card && (hit(dst, len) || hit(src, len)) => {
                                expected.get_or_insert((WHY_READ, Some(15)));
                            }
                            Step::Fill(_, src, len, _) if !on_card && hit(src, len) => {
                                expected.get_or_insert((WHY_READ, Some(16)));
                            }
                            Step::HostRead(src, len, _) if hit(src, len) => {
                                expected.get_or_insert((WHY_READ, Some(16)));
                            }
                            _ => {}
                        }
                    }
                    assert_eq!(blocked_by_items_in(&written, &[], &copies.items, &planned), expected);
                    // And the same as the checks without the switch, which
                    // read the plan from the thread's own.
                    PLANNED.with(|p| {
                        let mut p = p.borrow_mut();
                        p.clear();
                        p.extend(planned.keys().map(|&k| (k, Planned::Wait(0, 0, 1))));
                    });
                    let old = lists
                        .iter()
                        .filter_map(|steps| blocked_by_steps(&written, &[], steps.iter()))
                        .fold(None, |got: Option<(usize, Option<usize>)>, (why, stat)| match got {
                            Some((WHY_RUN, _)) => got,
                            _ if why == WHY_RUN => Some((WHY_RUN, None)),
                            Some(_) => got,
                            None => Some((why, stat)),
                        });
                    assert_eq!(old, expected, "{address} {mask}");
                    PLANNED.with(|p| p.borrow_mut().clear());
                }
            }
            copies.reset();
            assert!(copies.items.is_empty() && !copies.has_run && copies.writes.is_empty() && copies.lens.is_empty());
        }
    }

    #[test]
    fn exact_reads_remain_blocking_when_an_aliased_refresh_is_planned() {
        let refresh = CardStep {
            list: 0,
            step_idx: 0,
            at: 1,
            kind: CardKind::Refresh,
            from: 24,
            to: 32,
            src: 0,
            shadow_ptr: 7,
        };
        let exact = CardStep { step_idx: 1, at: 2, kind: CardKind::Read, ..refresh };
        let mut plan = HashMap::new();
        let check = |steps: &[CardStep], owner, plan: &HashMap<_, _>| {
            blocked_by_items_in(&[(16, 32)], &[(owner, 16, 32)], steps, plan)
        };
        assert_eq!(check(&[refresh, exact], 7, &plan), None);
        assert_eq!(check(&[refresh], 8, &plan), Some((WHY_READ, Some(17))));
        plan.insert(1, Planned::Refresh(Vec::new()));
        assert_eq!(check(&[refresh], 8, &plan), None);
        assert_eq!(check(&[refresh, exact], 8, &plan), Some((WHY_READ, Some(17))));
        assert_eq!(check(&[exact], 0, &plan), Some((WHY_READ, Some(17))));
    }

    /// Nothing is gathered for the flight checks while no flight writes
    /// (the checks then never block), and a reset leaves no copy held.
    #[test]
    fn without_flight_writes_only_the_spans_and_writes_are_gathered() {
        let steps = [
            Step::Copy(40, 10, 4, StepFrom::CopyRegion),
            Step::Run(Box::new(|| {})),
            Step::HostRead(42, 8, Box::new(|| {})),
        ];
        let mut copies = SubmitCopies::default();
        copies.gather(0, &steps);
        copies.gather(2, &steps);
        assert!(copies.items.is_empty() && !copies.has_run);
        assert_eq!(copies.lens, [3, usize::MAX, 3]);
        assert_eq!(late_blocked_items(&copies), None);
        copies.reset();
        assert!(copies.spans.is_empty() && copies.lens.is_empty());
    }
}
