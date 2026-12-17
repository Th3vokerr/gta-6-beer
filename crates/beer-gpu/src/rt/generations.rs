//! Generations of the host structures, `BEER_RT_GENERATIONS=1` (off by default; on as well
//! with `BEER_RT_PUBLISH_AFTER_FENCE=1` or `BEER_RT_COMPACT=1`, which stand on it).
//!
//! Off, the record of a structure in [`MAP`] is replaced the moment a build or copy is
//! recorded, as it always was: a list recorded and not yet run, or one never run at all, has
//! changed what every other list sees from then on.
//!
//! On, each build or copy is one generation ([`Generation`]) that never changes once made. A
//! generation just recorded is pending, seen by its own list only ([`Versions::for_list`]);
//! once its list is submitted it is what every list sees; its list reset without a
//! submission takes it back ([`Recordings`]). A list that builds from a structure, copies it
//! or binds it holds the whole generation (buffer, slab range, span, the bottom levels a top
//! level was built over, copies of positions and its instance array) until the list is reset.
//! A generation replaced goes once every submission started by then has finished. A copy
//! whose source another list may still be writing is refused ([`CopyAccess`]). Heap slots show
//! a top level's generation once the submission that built it has landed ([`Publish`]).
//!
//! Lock order: [`MAP`], then [`HEAP_SLOTS`], then [`COPY_ACCESS`]. No list is called, nothing
//! retired and no descriptor made with one of them held.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::*;

/// Whether `name` is set to turn a switch on (`1`, `on` or `true`).
pub(super) fn switch_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
    })
}

/// `BEER_RT_GENERATIONS=1`: the generation model (above). Also on when publication after the
/// fence or static compaction is asked for, which need it.
pub(super) fn generations() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = switch_on("BEER_RT_GENERATIONS");
        let needed = super::topslots::publish_after_fence() || super::compact::wanted();
        let on = asked || needed;
        if on {
            tracing::info!(
                asked,
                "host ray tracing: generations on (BEER_RT_GENERATIONS); a build is seen by other lists once \
                 its list is submitted, and a replaced structure goes once the GPU is done with it"
            );
        }
        on
    })
}

// ---- generations ----

/// One recording of a structure, never changed once made, with everything it owns
/// ([`Structure`]). An address can be freed and used again, even with the same buffer and
/// card address, so the first build of an allocation gives it an epoch of its own
/// (`allocation`); a build in place keeps its allocation's.
pub(super) struct Generation<T = Structure> {
    pub(super) allocation: u64,
    pub(super) build: u64,
    /// The list it was recorded on ([`HostList::id`]); 0 for one recorded and submitted at once.
    pub(super) list: u64,
    pub(super) data: T,
}

impl<T> std::ops::Deref for Generation<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

static NEXT_BUILD: AtomicU64 = AtomicU64::new(1);

/// A list can be reset without running, submitted out of recording order, or submitted more
/// than once. The recordings outstanding are kept, with the last one submitted. A replacement
/// stays a guess until its list is submitted: cancelling it leaves the standing allocation and
/// the slots that show it as they are.
pub(super) struct Versions<T = Structure> {
    pub(super) pending: smallvec::SmallVec<[Arc<Generation<T>>; 1]>,
    pub(super) submitted: Option<Arc<Generation<T>>>,
    pub(super) submission: u64,
    pub(super) published: u64,
}

impl<T> Versions<T> {
    pub(super) fn new() -> Self {
        Self { pending: smallvec::SmallVec::new(), submitted: None, submission: 0, published: 0 }
    }

    #[cfg(test)]
    fn record(&mut self, data: T) -> Arc<Generation<T>> {
        self.record_writer(data, false)
    }

    #[cfg(test)]
    fn record_writer(&mut self, data: T, replacement: bool) -> Arc<Generation<T>> {
        self.record_on(data, replacement, 0)
    }

    pub(super) fn record_on(&mut self, data: T, replacement: bool, list: u64) -> Arc<Generation<T>> {
        let build = NEXT_BUILD.fetch_add(1, Ordering::Relaxed);
        let allocation = self.latest().filter(|_| !replacement).map_or(build, |g| g.allocation);
        let g = Arc::new(Generation { allocation, build, list, data });
        self.pending.push(g.clone());
        g
    }

    /// The newest recording, pending or submitted. (Without the generations nothing is ever
    /// pending: the one submitted, read as directly as the record was before.)
    pub(super) fn latest(&self) -> Option<&Arc<Generation<T>>> {
        if self.pending.is_empty() {
            return self.submitted.as_ref();
        }
        self.pending.last().into_iter().chain(self.submitted.as_ref()).max_by_key(|g| g.build)
    }

    /// What `list` sees: its own newest pending recording (earlier commands of the same list
    /// run before its later ones), else the one submitted. Another list's pending recording
    /// can still be cancelled.
    pub(super) fn for_list(&self, list: u64) -> Option<&Arc<Generation<T>>> {
        self.pending.iter().rev().find(|g| g.list == list).or(self.submitted.as_ref())
    }

    /// Every generation a list recorded now may meet when it runs.
    pub(super) fn readers(&self) -> impl Iterator<Item = &Arc<Generation<T>>> {
        self.pending.iter().chain(self.submitted.iter())
    }

    pub(super) fn take_pending(&mut self, g: &Generation<T>) -> Option<Arc<Generation<T>>> {
        let i = self.pending.iter().position(|p| p.build == g.build)?;
        Some(self.pending.remove(i))
    }

    /// `g`'s list is submitted (`replay`: again): it is what every list sees. The submission's
    /// number here and the generation it replaces.
    pub(super) fn submit(&mut self, g: &Arc<Generation<T>>, replay: bool) -> Option<(u64, Option<Arc<Generation<T>>>)> {
        // Every pending writer is owned by its recording. A committed replacement supersedes
        // older leases, even if one of their lists is submitted late.
        if replay {
            if self.submitted.as_ref()?.allocation != g.allocation {
                return None;
            }
        } else if self.take_pending(g).is_none() {
            return None;
        }
        self.pending.retain(|p| p.allocation >= g.allocation);
        self.submission += 1;
        Some((self.submission, self.submitted.replace(g.clone())))
    }

    /// The submission `submission` of `g` has landed: true if it is the newest to land of the
    /// allocation standing, claimed under [`MAP`] with the slots' swap. Later submissions can
    /// still be in flight.
    pub(super) fn publish(&mut self, g: &Generation<T>, submission: u64) -> bool {
        if submission <= self.published
            || submission > self.submission
            || self.submitted.as_ref().is_none_or(|s| s.allocation != g.allocation)
        {
            return false;
        }
        self.published = submission;
        true
    }
}

impl<T> std::ops::Deref for Versions<T> {
    type Target = Generation<T>;
    fn deref(&self) -> &Self::Target {
        self.latest().expect("an empty record is taken out of the map under its lock")
    }
}

/// The host structures by name, each with its generations ([`MAP`]).
pub(super) type Structures = BTreeMap<u64, Versions>;

/// Off: `s` replaces the record at `at` at once, as a build or copy always did. The record
/// replaced drops here, under the map's lock, as before. Off, nothing but the map holds a
/// record, so one standing is replaced where it is (no allocation, no counter); only a name
/// seen for the first time makes one.
pub(super) fn put_now(m: &mut Structures, at: u64, s: Structure) {
    let new = bottom(&s);
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&at));
    let v = m.entry(at).or_insert_with(Versions::new);
    let old_bottom = v.latest().and_then(|g| bottom(g));
    let replaced = match v.submitted.as_mut().and_then(Arc::get_mut).filter(|_| v.pending.is_empty()) {
        Some(standing) => Some(std::mem::replace(&mut standing.data, s)),
        None => {
            let g = v.record_on(s, false, 0);
            let old = v.submit(&g, false).and_then(|(_, old)| old);
            drop(g);
            old.and_then(|old| Arc::try_unwrap(old).ok()).map(|old| old.data)
        }
    };
    if new != old_bottom {
        BOTTOMS.fetch_add(1, Ordering::Release);
    }
    drop(replaced);
}

// ---- copies ----

/// A native structure copy is encoded when it is recorded. A copy whose source another list
/// may still write (pending, or submitted and able to be submitted again) is refused before
/// it is encoded, and the source is kept from new writers until the copying list can no longer
/// be submitted again. Builds and copies into an address claim it as writers first.
#[derive(Default)]
pub(super) struct CopyAccess {
    pub(super) writers: smallvec::SmallVec<[u64; 1]>,
    pub(super) readers: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CopySource {
    SameList,
    Pinned,
}

impl CopyAccess {
    pub(super) fn write(&mut self, list: u64) -> bool {
        if self.readers != 0 {
            return false;
        }
        self.writers.push(list);
        true
    }

    pub(super) fn read<T>(&mut self, versions: &Versions<T>, list: u64) -> Option<CopySource> {
        let source = versions.latest()?;
        if source.list == list {
            // The same native list always runs this writer before the copy.
            return Some(CopySource::SameList);
        }
        // A list submitted again can run between two writes of one list, with neither writer
        // pending any more: the list alone cannot tell the bytes between from the last ones.
        if versions.submitted.as_ref()?.build != source.build
            || !versions.pending.is_empty()
            || self.writers.len() > 1
            || self.writers.first().is_some_and(|&writer| writer != source.list)
        {
            return None;
        }
        self.readers += 1;
        Some(CopySource::Pinned)
    }
}

/// How a copy is made: compacted to a size the card wrote, or a clone of the full size; and
/// whether the destination keeps the source's size queries (only those no writer can change).
pub(super) struct CopyPlan {
    pub(super) compact: Option<u64>,
    pub(super) size: u64,
    pub(super) keep_query: bool,
}

pub(super) fn copy_plan<T>(
    versions: &Versions<T>,
    access: Option<&CopyAccess>,
    size: u64,
    compact_requested: bool,
    query: impl FnOnce(&T) -> Option<u64>,
) -> CopyPlan {
    let stable = versions
        .submitted
        .as_ref()
        .filter(|_| versions.pending.is_empty() && access.is_none_or(|a| a.writers.is_empty()));
    let compact = stable.filter(|_| compact_requested).and_then(|g| query(&g.data));
    CopyPlan { compact, size: compact.unwrap_or(size), keep_query: stable.is_some() }
}

/// The claims of the lists recording now, by structure name ([`CopyAccess`]).
pub(super) static COPY_ACCESS: Mutex<BTreeMap<u64, CopyAccess>> = Mutex::new(BTreeMap::new());

/// One list's claims ([`COPY_ACCESS`]), held by the list until it is reset, which covers a
/// cancelled recording and one submitted more than once. Taken after [`MAP`] where both are.
pub(super) struct ListAccess {
    pub(super) list: u64,
    pub(super) writes: Vec<u64>,
    pub(super) read: Option<u64>,
}

impl ListAccess {
    pub(super) fn new(list: u64) -> Self {
        Self { list, writes: Vec::new(), read: None }
    }

    pub(super) fn write(&mut self, access: &mut BTreeMap<u64, CopyAccess>, at: u64) -> bool {
        if !access.entry(at).or_default().write(self.list) {
            return false;
        }
        self.writes.push(at);
        true
    }

    /// The title's scratch at `gpu` (`range` bytes) for a build that needs `need`: `None`, and
    /// the build's claim given back, when it does not fit. A refit made a full build needs the
    /// full build's scratch.
    pub(super) fn recheck_scratch(&mut self, dest: u64, gpu: u64, range: u64, need: u64) -> Option<u64> {
        if checked_title_scratch(gpu, range, need).is_some() {
            return Some(gpu);
        }
        self.release(dest);
        None
    }

    /// Gives back one of this list's claims of `dest`: a job that will never write it, even
    /// submitted again. Another claim of the same list on `dest` stays. Takes [`COPY_ACCESS`]:
    /// never under [`MAP`] or a list call.
    pub(super) fn release(&mut self, dest: u64) {
        let Some(i) = self.writes.iter().position(|&at| at == dest) else { return };
        let mut cancelled = Self::new(self.list);
        cancelled.writes.push(self.writes.swap_remove(i));
    }

    pub(super) fn copy<T>(&mut self, source: u64, versions: &Versions<T>, dest: u64) -> bool {
        let mut access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        if !self.write(&mut access, dest) {
            return false;
        }
        match access.entry(source).or_default().read(versions, self.list) {
            Some(kind) => {
                self.read = (kind == CopySource::Pinned).then_some(source);
                true
            }
            None => false,
        }
    }
}

impl Drop for ListAccess {
    fn drop(&mut self) {
        if self.writes.is_empty() && self.read.is_none() {
            return;
        }
        let mut access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        for at in self.writes.iter().copied().chain(self.read) {
            let Some(a) = access.get_mut(&at) else { continue };
            if self.read == Some(at) {
                a.readers -= 1;
            } else if let Some(i) = a.writers.iter().position(|&id| id == self.list) {
                a.writers.swap_remove(i);
            }
            if a.readers == 0 && a.writers.is_empty() {
                access.remove(&at);
            }
        }
    }
}

/// The title's scratch for one build: at `gpu`, `range` bytes, for a build of `need` bytes.
/// `None` (counted) when there is none, it is not on 256 bytes or it is too short. Checked
/// again where a refit becomes a full build.
pub(super) fn checked_title_scratch(gpu: u64, range: u64, need: u64) -> Option<(u64, u64)> {
    let why = if gpu == 0 {
        C_SCRATCH_NONE
    } else if !gpu.is_multiple_of(256) {
        C_SCRATCH_UNALIGNED
    } else if range < need {
        C_SCRATCH_SHORT
    } else {
        return Some((gpu, range));
    };
    C[why].fetch_add(1, Ordering::Relaxed);
    None
}

// ---- the map's records ----

/// A record taken out of the map, with what heap slots showed of it: dropped (retired) with
/// no lock of this module held.
pub(super) struct Displaced {
    pub(super) versions: Versions,
    pub(super) _shown: Vec<Shown>,
}

/// Takes the record at `at` out of the map; on, the heap slots that show it stop showing it.
pub(super) fn gone(m: &mut Structures, at: u64) -> Option<Displaced> {
    let versions = m.remove(&at)?;
    if versions.readers().any(|g| !g.top) {
        BOTTOMS.fetch_add(1, Ordering::Release);
    }
    let mut shown = Vec::new();
    if generations() && versions.readers().any(|g| g.top) {
        unshow(at, &mut shown);
    }
    Some(Displaced { versions, _shown: shown })
}

/// The heap slots of the top level at `at` show nothing (made again at their next bind).
fn unshow(at: u64, shown: &mut Vec<Shown>) {
    if let Some(s) = heap_slots_mut().as_mut() {
        if let Some(old) = s.built.remove(&at) {
            shown.push(old);
        }
        for (title, now) in s.by_handle.values_mut() {
            if *title == at
                && let Some(old) = now.take()
            {
                shown.push(old);
            }
        }
    }
}

/// The newest generation at `at`.
pub(super) fn current(at: u64) -> Option<Arc<Generation>> {
    map_read().as_ref()?.get(&at)?.latest().cloned()
}

/// A placement or copy failed after the title or the driver was asked: the record at `at`
/// ends if it is still the generation `previous` sized against, never a newer one.
pub(super) fn discard_previous(at: u64, previous: Option<&Arc<Generation>>) {
    let Some(previous) = previous else { return };
    let old = {
        let mut guard = map();
        let Some(m) = guard.as_mut() else { return };
        if m.get(&at).is_none_or(|s| s.build != previous.build) {
            return;
        }
        gone(m, at)
    };
    ended(at, old);
}

/// The record at `at` ends.
pub(super) fn discard(at: u64) {
    let old = map().as_mut().and_then(|m| gone(m, at));
    ended(at, old);
}

/// The builds and copies one call recorded on a list. Its submission step makes them what
/// every list sees ([`Recordings::submit`]); a list reset without a submission drops the step,
/// which takes back these builds only. It keeps every writer and the generations it read until
/// the list is reset.
#[derive(Default)]
pub(super) struct Recordings {
    pub(super) writes: Vec<(u64, Arc<Generation>)>,
    pub(super) prior: Vec<Arc<Generation>>,
    /// What goes with the generations these replace, once the GPU is done with them (static
    /// compaction's count of the bytes it holds twice, `super::compact`).
    pub(super) with_replaced: Mutex<Vec<Box<dyn std::any::Any + Send>>>,
    submitted: AtomicBool,
}

impl Recordings {
    pub(super) fn put(&mut self, m: &mut Structures, at: u64, list: u64, data: Structure) {
        let old = m.get(&at);
        let changed = old.and_then(|s| s.for_list(list)).and_then(|g| bottom(g)) != bottom(&data);
        // A top level built in another buffer of its rotation (`super::topslots`) is the same
        // allocation, moved: its heap slots follow it when it lands.
        let replacement = old.is_some_and(|s| {
            let rotated = s.top && data.top && s.slot.is_some() && data.slot.is_some();
            !rotated
                && (s.top != data.top
                    || s.gpu != data.gpu
                    || s.resource != data.resource
                    || s.lease.as_ref().map(Arc::as_ptr) != data.lease.as_ref().map(Arc::as_ptr))
        });
        if let Some(s) = old {
            self.prior.extend(s.readers().cloned());
        }
        let g = m.entry(at).or_insert_with(Versions::new).record_on(data, replacement, list);
        self.writes.push((at, g));
        if changed {
            BOTTOMS.fetch_add(1, Ordering::Release);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.remove(&at));
    }

    /// The recordings go with `list`: made what every list sees at its submission.
    pub(super) fn attach(self, list: &HostList) {
        if self.writes.is_empty() {
            return;
        }
        list.defer_host(move || self.submit());
    }

    fn submit(&self) {
        let replay = self.submitted.swap(true, Ordering::Relaxed);
        let mut old = Vec::new();
        let mut shown = Vec::new();
        let mut publish = Vec::new();
        let mut landed = Vec::new();
        {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            for (dest, g) in &self.writes {
                let Some(s) = m.get_mut(dest) else { continue };
                // The submission changes what other lists see, and may take pending writers of
                // superseded allocations out.
                let changed = s.submitted.as_ref().and_then(|p| bottom(p)) != bottom(g)
                    || s.pending.iter().any(|p| p.allocation < g.allocation && bottom(p) != bottom(g));
                let Some((submission, previous)) = s.submit(g, replay) else { continue };
                if previous.as_ref().is_some_and(|p| p.top && p.allocation != g.allocation) {
                    unshow(*dest, &mut shown);
                }
                old.extend(previous);
                if changed {
                    BOTTOMS.fetch_add(1, Ordering::Release);
                }
                if g.top {
                    publish.push(Publish { dest: *dest, generation: g.clone(), submission });
                }
                if !replay && super::compact::candidate(g) {
                    landed.push((*dest, Arc::downgrade(g)));
                }
            }
        }
        let with_replaced = std::mem::take(&mut *self.with_replaced.lock().unwrap_or_else(|e| e.into_inner()));
        // The submission running this has started: retiring here covers the lists submitted
        // after the recording and before this writer ran.
        if !old.is_empty() || !shown.is_empty() || !with_replaced.is_empty() {
            crate::host::retire((old, shown, with_replaced));
        }
        if !publish.is_empty() {
            H[H_RETIRED].fetch_add(publish.len() as u64, Ordering::Relaxed);
            crate::host::when_landed(move || drop(publish));
        }
        if !landed.is_empty() {
            crate::host::when_landed(move || super::compact::landed(landed));
        }
    }
}

impl Drop for Recordings {
    fn drop(&mut self) {
        if !self.submitted.load(Ordering::Relaxed) && !self.writes.is_empty() {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            for (at, g) in self.writes.iter().rev() {
                let Some(s) = m.get_mut(at) else { continue };
                let before = s.for_list(g.list).and_then(|p| bottom(p));
                // `self.writes` still owns the generation taken out.
                if s.take_pending(g).is_none() {
                    continue;
                }
                if s.latest().is_none() {
                    m.remove(at);
                }
                if before != m.get(at).and_then(|v| v.for_list(g.list)).and_then(|p| bottom(p)) {
                    BOTTOMS.fetch_add(1, Ordering::Release);
                }
            }
        }
    }
}

// ---- the bottom levels a top level reads ----

/// Scoped [`Live`]s kept at once: one per list recording top levels while bottom-level builds
/// are pending, so lists recording at once do not evict each other's.
pub(super) const LIVE_SCOPED: usize = 4;

/// The [`Live`]s made at one count of [`BOTTOMS`]: the one every list may use, and those of
/// one list each ([`Live::list`]). Entries of an older count go when one of a newer count is
/// kept.
pub(super) struct LiveCache<T> {
    at: u64,
    shared: Option<Arc<T>>,
    pub(super) scoped: [Option<(u64, Arc<T>)>; LIVE_SCOPED],
    /// The scoped entry replaced next when all are taken.
    next: usize,
}

impl<T> LiveCache<T> {
    pub(super) const fn new() -> Self {
        Self { at: 0, shared: None, scoped: [const { None }; LIVE_SCOPED], next: 0 }
    }

    /// The entry made at `at` that `list` may use.
    pub(super) fn get(&self, at: u64, list: u64) -> Option<Arc<T>> {
        if self.at != at {
            return None;
        }
        if let Some(shared) = &self.shared {
            return Some(shared.clone());
        }
        self.scoped.iter().flatten().find(|(id, _)| *id == list).map(|(_, live)| live.clone())
    }

    /// Keeps `live`, made at `at` (for `scope` only, if one is given). What it lets go of is
    /// given back, to be dropped with no lock held.
    pub(super) fn put(&mut self, at: u64, scope: Option<u64>, live: Arc<T>) -> smallvec::SmallVec<[Arc<T>; LIVE_SCOPED + 2]> {
        let mut old = smallvec::SmallVec::new();
        if self.at != at {
            if at < self.at {
                // Made from an older map than one kept: not kept.
                return old;
            }
            self.at = at;
            old.extend(self.shared.take());
            old.extend(self.scoped.iter_mut().filter_map(|e| e.take().map(|(_, l)| l)));
            self.next = 0;
        }
        match scope {
            None => old.extend(self.shared.replace(live)),
            Some(list) => {
                let i = self
                    .scoped
                    .iter()
                    .position(|e| e.as_ref().is_some_and(|(id, _)| *id == list))
                    .or_else(|| self.scoped.iter().position(Option::is_none))
                    .unwrap_or_else(|| {
                        let i = self.next;
                        self.next = (i + 1) % LIVE_SCOPED;
                        i
                    });
                old.extend(self.scoped[i].replace((list, live)).map(|(_, l)| l));
            }
        }
        old
    }
}

/// The tables of `cache` if they were made before the count of bottom levels seen at the
/// sweep before (`previous`, now `current`): after a change of bottom levels with no top level
/// built since, no list uses them again, yet they hold their position ranges, slab leases and
/// sparse spans. Left in the cache an empty one at `current`; `None` while the cache is busy
/// (a rebuild may be uploading a table) or the tables are not that old, so that a rebuild
/// replaces them as before.
pub(super) fn take_stale_tables<T>(
    cache: &std::sync::RwLock<LiveCache<T>>,
    current: u64,
    previous: &AtomicU64,
) -> Option<LiveCache<T>> {
    let cutoff = previous.swap(current, Ordering::Relaxed).min(current);
    let mut kept = cache.try_write().ok()?;
    if kept.at >= cutoff || (kept.shared.is_none() && kept.scoped.iter().all(Option::is_none)) {
        return None;
    }
    let empty = LiveCache { at: current, ..LiveCache::new() };
    Some(std::mem::replace(&mut *kept, empty))
}

// ---- what lists hold ----

/// `list` holds the whole generation `g` until it is reset, once however often it names it.
/// Never by a card address, which a later generation can have too.
pub(super) fn keep_generation(list: &HostList, g: Arc<Generation>) {
    if list.first(Arc::as_ptr(&g) as usize) {
        list.hold(Box::new(g));
    }
}

/// The generations of the top level `s` a list recorded now may meet, with `built` (its
/// generation the heap slots show), put after what `held` has: the newest, every other outstanding one, and `built` if neither is
/// it. The caller holds [`MAP`] (read), then [`HEAP_SLOTS`].
pub(super) fn readers_into<T, A: smallvec::Array<Item = Arc<Generation<T>>>>(
    s: &Versions<T>,
    built: Option<&Arc<Generation<T>>>,
    held: &mut smallvec::SmallVec<A>,
) {
    let start = held.len();
    let Some(newest) = s.latest() else { return };
    held.push(newest.clone());
    held.extend(s.readers().filter(|g| g.build != newest.build).cloned());
    if let Some(g) = built
        && !held[start..].iter().any(|owner| Arc::ptr_eq(owner, g))
    {
        held.push(g.clone());
    }
}

/// The distinct title addresses of a dispatch's heap slots: the first 32 inline (a frame's
/// views of top levels are few), the rest in a set.
#[derive(Default)]
pub(super) struct Titles {
    inline: [u64; 32],
    len: usize,
    spill: crate::host::FastSet<u64>,
}

impl Titles {
    /// True the first time `title` is put in.
    pub(super) fn insert(&mut self, title: u64) -> bool {
        if self.inline[..self.len].contains(&title) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = title;
            self.len += 1;
            return true;
        }
        self.spill.insert(title)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.inline[..self.len].iter().copied().chain(self.spill.iter().copied())
    }
}

/// The top level a dispatch on `list` recorded now binds at `title`, and the generations it
/// holds for that ([`readers_into`]): the newest one (with publication after the fence, the one the
/// heap slots show where another list's build is newer, `super::topslots::bound`); `None` for
/// no top level there.
pub(super) fn bind(list: u64, title: u64) -> Option<(Arc<Generation>, smallvec::SmallVec<[Arc<Generation>; 4]>)> {
    let guard = map_read();
    let s = guard.as_ref().and_then(|m| m.get(&title)).filter(|s| s.top)?;
    let slots = heap_slots();
    let built = slots.as_ref().and_then(|h| h.built.get(&title)).and_then(|shown| shown.generation.as_ref());
    let mut held: smallvec::SmallVec<[Arc<Generation>; 4]> = smallvec::SmallVec::new();
    readers_into(s, built, &mut held);
    let bound = match super::topslots::bound(s, built, list) {
        Some(g) => g,
        None => held.first()?.clone(),
    };
    Some((bound, held))
}

// ---- heap slots ----

/// The top level at `dest` built by `generation`, whose list's submission (its number here,
/// `submission`) has landed: dropped then. If it is still the newest of its allocation to land,
/// heap slots show it: a slot that shows the same address keeps it in place of what it kept; a
/// slot that showed another address is made again. Checked under [`MAP`], then
/// [`HEAP_SLOTS`], before any slot changes; the slots are made again with both let go of
/// (making a slot calls [`show`]).
pub(super) struct Publish {
    pub(super) dest: u64,
    pub(super) generation: Arc<Generation>,
    pub(super) submission: u64,
}

impl Drop for Publish {
    fn drop(&mut self) {
        let mut old = Vec::new();
        let mut handles = Vec::new();
        {
            let mut map = map();
            let Some(v) = map.as_mut().and_then(|m| m.get_mut(&self.dest)) else { return };
            let g = &self.generation;
            if !v.publish(g, self.submission) {
                return;
            }
            let mut guard = heap_slots_mut();
            let slots = guard.get_or_insert_with(Slots::default);
            let shown = Shown { resource: g.resource.clone(), gpu: g.gpu, span: None, holds: None, generation: Some(g.clone()) };
            for (&h, (title, now)) in &mut slots.by_handle {
                if *title != self.dest {
                    continue;
                }
                if now.as_ref().is_some_and(|s| s.gpu == g.gpu) {
                    old.extend(now.replace(shown.clone()));
                } else {
                    handles.push((h, *title));
                }
            }
            old.extend(slots.built.insert(self.dest, shown));
        }
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        super::topslots::published(&self.generation);
        if !old.is_empty() {
            crate::host::retire(old);
        }
        refresh_handles(handles);
    }
}

/// Makes the slots `handles` again, each only while it still holds a view of its title (the
/// title may have written it since); the others leave the registry.
pub(super) fn refresh_handles(handles: Vec<(u64, u64)>) {
    let mut stale = Vec::new();
    for (h, title) in handles {
        if crate::descriptor::structure_view_at(h) == Some(title) {
            crate::descriptor::remake(h, crate::descriptor::host::By::Write);
        } else {
            stale.push((h, title));
        }
    }
    remove_stale(&stale);
}

/// The slots of `stale` leave the registry, each only while it still names the same title.
pub(super) fn remove_stale(stale: &[(u64, u64)]) {
    if stale.is_empty() {
        return;
    }
    let mut old = Vec::new();
    if let Some(s) = heap_slots_mut().as_mut() {
        for &(h, title) in stale {
            if s.by_handle.get(&h).is_some_and(|(t, _)| *t == title)
                && let Some((_, Some(shown))) = s.by_handle.remove(&h)
            {
                old.push(shown);
            }
        }
    }
    if !old.is_empty() {
        crate::host::retire(old);
    }
}

/// What a heap slot shows, as a dispatch keeps it: its generation (which owns the buffer), or
/// the buffer alone (the empty top level, which lives as long as the process).
pub(super) enum SlotNow {
    Generation(Arc<Generation>),
    Resource(ID3D12Resource),
}

/// A heap slot as [`heap_structures`] reads it under one lock of [`HEAP_SLOTS`].
pub(super) struct SlotSeen {
    pub(super) handle: u64,
    pub(super) title: u64,
    pub(super) now: Option<SlotNow>,
}

/// A dispatch's read of [`HEAP_SLOTS`].
pub(super) type SlotsSeen = smallvec::SmallVec<[SlotSeen; 16]>;

/// What every slot of `slots` shows now (the caller holds [`HEAP_SLOTS`]).
fn read_slots(slots: Option<&Slots>) -> SlotsSeen {
    slots
        .map(|s| {
            s.by_handle
                .iter()
                .map(|(&handle, (title, now))| SlotSeen {
                    handle,
                    title: *title,
                    now: now.as_ref().map(|n| match &n.generation {
                        Some(g) => SlotNow::Generation(g.clone()),
                        None => SlotNow::Resource(n.resource.clone()),
                    }),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The slots, read under one lock of [`HEAP_SLOTS`], with [`SLOTS_EPOCH`] then.
pub(super) fn slots_snapshot() -> (SlotsSeen, u64) {
    let guard = heap_slots();
    let epoch = SLOTS_EPOCH.load(Ordering::Relaxed);
    (read_slots(guard.as_ref()), epoch)
}

/// The last pass of [`heap_structures`]: under [`MAP`] (read), then [`HEAP_SLOTS`], each once,
/// `slots` (read at `epoch`) is read again if a slot changed since ([`SLOTS_EPOCH`] moved), so
/// what the dispatch keeps and the titles whose readers it keeps are the registry's as this
/// pass sees it; then every distinct title's readers ([`readers_into`]) are put in `held`.
/// What the slots showed before a read again is given back, to be dropped by the caller with
/// no lock held.
pub(super) fn slot_owners(slots: &mut SlotsSeen, epoch: u64, held: &mut smallvec::SmallVec<[Arc<Generation>; 16]>) -> SlotsSeen {
    let guard = map_read();
    let heap = heap_slots();
    let retired = if SLOTS_EPOCH.load(Ordering::Relaxed) == epoch {
        SlotsSeen::new()
    } else {
        std::mem::replace(slots, read_slots(heap.as_ref()))
    };
    if let Some(m) = guard.as_ref() {
        let mut titles = Titles::default();
        for slot in slots.iter() {
            titles.insert(slot.title);
        }
        let built = heap.as_ref().map(|h| &h.built);
        for title in titles.iter() {
            if let Some(s) = m.get(&title).filter(|s| s.top) {
                let g = built.and_then(|b| b.get(&title)).and_then(|shown| shown.generation.as_ref());
                readers_into(s, g, held);
            }
        }
    }
    retired
}

/// [`super::heap_structures`] with generations: one snapshot of the slots, the cold path (slots
/// let go of or made again) only where one is stale or unmade, then one pass under [`MAP`] and
/// [`HEAP_SLOTS`] for what the dispatch keeps. The number of slots showing a structure.
pub(super) fn heap_structures(list: &HostList) -> usize {
    let (mut slots, mut epoch) = slots_snapshot();
    // A slot the title wrote with another view since is let go of here. The title writes its
    // descriptor records in its own memory (and copies them whole), so this is asked of the
    // records on every dispatch: no write of theirs reaches this module.
    let mut stale: smallvec::SmallVec<[(u64, u64); 4]> = smallvec::SmallVec::new();
    let mut unmade: Vec<(u64, u64)> = Vec::new();
    for slot in &slots {
        if crate::descriptor::structure_view_at(slot.handle) != Some(slot.title) {
            stale.push((slot.handle, slot.title));
        } else if slot.now.is_none() {
            unmade.push((slot.handle, slot.title));
        }
    }
    if !stale.is_empty() || !unmade.is_empty() {
        remove_stale(&stale);
        if !unmade.is_empty() {
            refresh_handles(unmade);
        }
        if SLOTS_EPOCH.load(Ordering::Relaxed) != epoch {
            (slots, epoch) = slots_snapshot();
        }
    }
    let mut held: smallvec::SmallVec<[Arc<Generation>; 16]> = smallvec::SmallVec::new();
    let retired = slot_owners(&mut slots, epoch, &mut held);
    drop(retired);
    let shown = slots.iter().filter(|slot| slot.now.is_some()).count();
    for slot in slots {
        match slot.now {
            Some(SlotNow::Generation(g)) => keep_generation(list, g),
            Some(SlotNow::Resource(r)) => list.keep(&r),
            None => {}
        }
    }
    for g in held {
        keep_generation(list, g);
    }
    shown
}

// ---- builds ----

/// A build of [`record_jobs`] whose allocations are made, waiting to be published into
/// [`MAP`] with the others of its batch ([`publish_builds`]).
pub(super) struct AcceptedBuild<'p> {
    pub(super) k: usize,
    pub(super) dest: u64,
    /// The build of the generation it was sized against (`None`: none stood).
    pub(super) previous: Option<u64>,
    /// The title's scratch; `None`: a range of the layer's, placed at publication.
    pub(super) title_scratch: Option<u64>,
    pub(super) need: u64,
    pub(super) post: Option<&'p Arc<PostBuild>>,
    pub(super) updating: bool,
    pub(super) counter: usize,
    pub(super) desc: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    /// Its record; `compactable`, `compacted` and `updated` are set at publication from the
    /// standing record then.
    pub(super) structure: Structure,
}

/// Where [`publish_builds`] puts what [`record_jobs`] goes on with.
pub(super) struct PublishedInto<'a> {
    pub(super) list: u64,
    pub(super) writes: &'a mut Vec<(usize, Arc<Range>)>,
    pub(super) scratch_len: &'a mut u64,
    pub(super) build_memory: &'a mut Vec<(Result<u64, u64>, u64, u64)>,
    pub(super) build_resources: &'a mut Vec<ID3D12Resource>,
    pub(super) slots: &'a mut u32,
    pub(super) recording: &'a mut Recordings,
    pub(super) descs: &'a mut Vec<(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>)>,
    #[cfg(feature = "diagnostics")]
    pub(super) published: &'a mut Vec<(usize, bool)>,
}

/// The destinations of one batch: a repeat must see the builds before it published
/// ([`record_jobs`] publishes the batch so far first).
#[derive(Default)]
pub(super) struct DestBatch {
    seen: crate::host::FastSet<u64>,
}

impl DestBatch {
    /// True if `dest` was in the batch before.
    pub(super) fn repeat(&mut self, dest: u64) -> bool {
        !self.seen.insert(dest)
    }
}

/// Whether the record at `dest` is still the generation of build `previous` (`None`: none).
/// A newer writer is never erased.
pub(super) fn still_previous<T>(m: &BTreeMap<u64, Versions<T>>, dest: u64, previous: Option<u64>) -> bool {
    m.get(&dest).map(|s| s.build) == previous
}

/// Publishes `accepted` (emptied) into [`MAP`] under one write lock, in job order: each is
/// checked against the generation it was sized against, and a build another writer overtook
/// is dropped (after the lock is let go of: its lease and range go back) and its claim of the
/// destination given back ([`ListAccess::release`]), so a later copy from the other writer is
/// not refused for a write that never happens.
pub(super) fn publish_builds(accepted: &mut Vec<AcceptedBuild<'_>>, into: &mut PublishedInto<'_>, access: &mut ListAccess) {
    if accepted.is_empty() {
        return;
    }
    let mut rejected: smallvec::SmallVec<[AcceptedBuild<'_>; 2]> = smallvec::SmallVec::new();
    {
        let mut guard = map();
        let m = guard.get_or_insert_with(BTreeMap::new);
        for mut b in accepted.drain(..) {
            if !still_previous(m, b.dest, b.previous) {
                rejected.push(b);
                continue;
            }
            if !b.structure.top
                && let Some(r) = &b.structure.range
            {
                into.writes.push((b.k, r.clone()));
            }
            let scratch = match b.title_scratch {
                Some(at) => Ok(at),
                None => {
                    let at = *into.scratch_len;
                    *into.scratch_len += b.need.max(1).next_multiple_of(256);
                    Err(at)
                }
            };
            into.build_memory.push((scratch, b.need, b.structure.size));
            collect_build_resource(into.build_resources, &b.structure.resource);
            // Its compacted size's qword.
            let slot = b.post.map(|p| {
                *into.slots += 1;
                (p.clone(), *into.slots - 1)
            });
            let at = slot.as_ref().map(|s| s.1);
            // (an update keeps the full build's qword of the structure it updates, and its own
            // is its newest update's, [`Structure::compacted_size`])
            if b.updating && m.get(&b.dest).is_some_and(|s| s.resized()) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated, prev_compactable) = if b.updating {
                let prev = m.get(&b.dest);
                (prev.and_then(|s| s.compacted.clone()), slot, prev.is_some_and(|s| s.compactable))
            } else {
                (slot, None, false)
            };
            b.structure.compactable = compactable_after_build(b.structure.build_flags, b.updating, prev_compactable);
            b.structure.compacted = compacted;
            b.structure.updated = updated;
            into.recording.put(m, b.dest, into.list, b.structure);
            into.descs.push((b.desc, b.k, at));
            C[b.counter].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            into.published.push((b.k, b.updating));
        }
    }
    // MAP is let go of: the rejected builds' resources go back, then one claim each (a repeat
    // of the destination accepted keeps its own).
    for b in rejected {
        let dest = b.dest;
        drop(b);
        access.release(dest);
    }
}

/// [`super::record_jobs`] with generations. Every destination is claimed first, the decodes
/// run, the instance tables are made ready, then each build is sized against the generation
/// standing (one read of the map for the batch) and published with the batch under one write
/// lock; only then are the instance arrays written (an array is never written for a build that
/// is refused), and the builds recorded. Whether a pass of ours ran.
pub(super) fn record_jobs(ready: &Ready, l: &HostList, mut jobs: Vec<Job>, rehydrate: bool) -> bool {
    let _zone = beer_tracy::zone!("ray tracing: host structure builds recorded");
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else { return false };
    place_transforms(l, &mut jobs);
    if jobs.is_empty() {
        return false;
    }
    // The writes are claimed before anything is prepared: a copy recorded on another list
    // must see its exact source whenever it runs.
    let mut access = ListAccess::new(l.id());
    {
        let mut active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|j| access.write(&mut active, j.dest));
    }
    if jobs.is_empty() {
        return false;
    }
    // Decoded indices ([`decoded_indices`]) and positions (12 bytes a vertex): one buffer for
    // the call.
    let decoded: u64 = jobs
        .iter()
        .flat_map(|j| {
            let indices = j.decodes.iter().map(|d| decoded_indices(d.2));
            indices.chain(j.positions.iter().map(|p| (u64::from(p.2) * 12).next_multiple_of(256)))
        })
        .sum();
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0
        && let Some(out) = buffer(decoded, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing decoded inputs")
    {
        // SAFETY: an open list and a live buffer.
        let base = unsafe {
            // Prior title writes to the vertex and index inputs are unknown: global, unless
            // the scoped barriers are asked for.
            if scoped_uav() {
                l.list.ResourceBarrier(&[resource_uav_barrier(&out)]);
            } else {
                l.list.ResourceBarrier(&[uav_barrier()]);
            }
            out.GetGPUVirtualAddress()
        };
        let mut at = 0u64;
        if jobs.iter().any(|j| !j.decodes.is_empty()) {
            ready.decode.bind(l);
        }
        for job in &mut jobs {
            for &(g, (source, bias), triangles, swap, ib_bytes) in &job.decodes {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let vertex_count = job.geometries[g].Anonymous.Triangles.VertexCount;
                    let constants = [triangles, u32::from(swap), bias as u32, vertex_count, ib_bytes];
                    l.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, base + at);
                    l.list.Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
                    job.geometries[g].Anonymous.Triangles.IndexBuffer = base + at;
                }
                at += decoded_indices(triangles);
                C[C_DECODED].fetch_add(1, Ordering::Relaxed);
            }
        }
        if jobs.iter().any(|j| !j.positions.is_empty()) {
            ready.positions.bind(l);
        }
        for job in &mut jobs {
            for &(g, (source, bias), vertices, stride) in &job.positions {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [vertices, stride, bias as u32, 0];
                    l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, base + at);
                    l.list.Dispatch(vertices.div_ceil(64).max(1), 1, 1);
                    job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = base + at;
                }
                at += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
        passes = true;
        written.push(out);
    } else if decoded > 0 {
        // No buffer: the structures with packed indices or quantised positions get none.
        jobs.retain(|j| {
            if j.decodes.is_empty() && j.positions.is_empty() {
                return true;
            }
            access.release(j.dest);
            discard(j.dest);
            false
        });
    }
    // The instance tables, made ready; the arrays are written only once the builds are
    // accepted.
    struct InstanceTable {
        out: ID3D12Resource,
        gpu: u64,
        addresses: [u64; 2],
        live: Arc<Live>,
    }
    let mut tables: Vec<(usize, InstanceTable)> = Vec::new();
    let mut table_upload = None;
    for (k, job) in jobs.iter().enumerate() {
        if job.instances.is_none() {
            continue;
        }
        let Some(out) = buffer(u64::from(job.count) * 64, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing instances")
        else {
            continue;
        };
        let live = live(l.id());
        let Some(addresses) = instance_table(&mut table_upload, &live, |live| upload_instance_table(l, live)) else {
            continue;
        };
        // SAFETY: a live buffer.
        let gpu = unsafe { out.GetGPUVirtualAddress() };
        tables.push((k, InstanceTable { out, gpu, addresses, live }));
    }
    // The builds.
    let mut descs = Vec::new();
    // The distinct destination resources of `descs`, for scoped UAV barriers around the
    // builds (several builds may share one block resource).
    let mut build_resources: Vec<ID3D12Resource> = Vec::new();
    // Each build's scratch: the title's (a host address) or a range of the layer's buffer (an
    // offset in it, for a rehydrate).
    let mut build_memory = Vec::new();
    let mut scratch_len = 0u64;
    // The bottom levels' copies to write (job, range).
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    // A refit the structure standing cannot take is a full build, so the original flags count
    // for the post-build buffer's room; it is made only once a build needs it.
    let max_slots = jobs.iter().filter(|j| j.flags & ALLOW_COMPACTION != 0).count() as u64;
    let post = std::cell::OnceCell::new();
    let mut slots = 0u32;
    let mut recording = Recordings::default();
    #[cfg(feature = "diagnostics")]
    let mut published: Vec<(usize, bool)> = Vec::new();
    {
        let mut accepted: Vec<AcceptedBuild<'_>> = Vec::with_capacity(jobs.len());
        let mut dests = DestBatch::default();
        // Every job's standing generation, and the one its list is sure runs before it (its
        // own newest, or the one submitted), under one read lock of the map.
        type Standing = (Option<Arc<Generation>>, Option<Arc<Generation>>);
        let standing = |m: Option<&Structures>, dest: u64| -> Standing {
            let v = m.and_then(|m| m.get(&dest));
            (v.and_then(|v| v.latest().cloned()), v.and_then(|v| v.for_list(l.id()).cloned()))
        };
        let snapshot: Vec<Standing> = {
            let guard = map_read();
            jobs.iter().map(|j| standing(guard.as_ref(), j.dest)).collect()
        };
        let mut published_into = PublishedInto {
            list: l.id(),
            writes: &mut writes,
            scratch_len: &mut scratch_len,
            build_memory: &mut build_memory,
            build_resources: &mut build_resources,
            slots: &mut slots,
            recording: &mut recording,
            descs: &mut descs,
            #[cfg(feature = "diagnostics")]
            published: &mut published,
        };
        let mut table_cursor = 0;
        for (k, job) in jobs.iter_mut().enumerate() {
            let dest = job.dest;
            // A destination already in this batch is read again once the builds before it
            // are published.
            let (previous, ordered) = if dests.repeat(dest) {
                publish_builds(&mut accepted, &mut published_into, &mut access);
                standing(map_read().as_ref(), dest)
            } else {
                snapshot[k].clone()
            };
            let refuse = |access: &mut ListAccess, previous: Option<&Arc<Generation>>| {
                access.release(dest);
                discard_previous(dest, previous);
            };
            let instances = next_indexed(&tables, &mut table_cursor, k);
            if job.top && job.count > 0 && instances.is_none() {
                Refusal::NoCopy.count();
                refuse(&mut access, previous.as_ref());
                continue;
            }
            // A top level of a rotation (publication after the fence) is built away from the
            // structure its update reads: that must be one sure to run first. In place, the
            // newest is read where it stands.
            let rotated = job.top && job.block.is_some() && super::topslots::publish_after_fence();
            let basis = if rotated { ordered } else { previous.clone() };
            let mut flags = job.flags;
            let geom_sig = geom_signature(job.top, job.count, &job.geometries);
            if flags & 0x20 != 0
                && !basis
                    .as_ref()
                    .is_some_and(|s| update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), job.top, flags, geom_sig))
            {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                flags &= !0x20;
            }
            let mut updating = flags & 0x20 != 0;
            if updating {
                // In-place AS updates must not re-flag ALLOW_COMPACTION or emit post-build
                // compacted-size queries on NVIDIA, avoiding Xid 109 / CardWait hangs on
                // updated/compacted BLASes.
                flags &= !ALLOW_COMPACTION;
            }
            let info = job.info;
            // Where it is built, and the structure an update reads there (card address and
            // size). One the title allocated: at its destination, in its block, or (a top
            // level of a rotation) in a buffer of its rotation no list may still read. A
            // rehydrate's: into the standing one's range where that is one and large enough,
            // else a new one.
            let span = job.span.as_ref().map(|s| s.0.clone());
            let in_place = |target: &super::topslots::Target| {
                basis.as_ref().filter(|_| updating).filter(|s| s.top == job.top && s.updatable && s.gpu == target.gpu).map(|s| (s.gpu, s.size))
            };
            let placed = match &job.block {
                Some(block) if rotated => super::topslots::target(job, block, span, previous.as_ref(), basis.as_ref(), updating),
                Some(block) => {
                    let room = build_room(job.span.as_ref().map(|s| s.1), Some(job.range));
                    let array = if job.top { instance_array_for(dest, u64::from(job.count) * 4) } else { None };
                    let target =
                        super::topslots::Target { resource: block.clone(), gpu: dest, lease: None, span, room, slot: None, array };
                    let source = in_place(&target);
                    Some((target, source))
                }
                None => {
                    let reuse = previous
                        .as_ref()
                        .filter(|s| s.top == job.top)
                        .and_then(|s| s.lease.clone())
                        .filter(|l| updating || l.len >= info.ResultDataMaxSizeInBytes);
                    if reuse.is_some() {
                        C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    }
                    reuse.or_else(|| Lease::take(info.ResultDataMaxSizeInBytes).map(Arc::new)).map(|lease| {
                        let target = super::topslots::Target {
                            resource: lease.resource.clone(),
                            gpu: lease.gpu,
                            room: lease.len,
                            lease: Some(lease),
                            span: None,
                            slot: None,
                            array: if job.top { instance_array_for(dest, u64::from(job.count) * 4) } else { None },
                        };
                        let source = in_place(&target);
                        (target, source)
                    })
                }
            };
            let Some((target, source)) = placed else {
                refuse(&mut access, previous.as_ref());
                continue;
            };
            if job.top && target.array.is_none() {
                // No room for its instance array (counted).
                refuse(&mut access, previous.as_ref());
                continue;
            }
            if updating && source.is_none() {
                if !rotated {
                    // The structure an update reads is not where it is built.
                    refuse(&mut access, previous.as_ref());
                    continue;
                }
                // No structure sure to run first: a full build, with the title's flags.
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                flags = job.flags & !0x20;
                updating = false;
            }
            // The bytes a build writes must fit where it is built ([`build_room`]). An update
            // the structure no longer takes is a full build here, and may be larger than the
            // range of a compacted structure: refused, not written over its neighbours.
            let full = info.ResultDataMaxSizeInBytes;
            let size = if updating { source.map_or(full, |s| s.1) } else { full };
            if size > target.room {
                C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                refuse(&mut access, previous.as_ref());
                continue;
            }
            let need = if updating { info.UpdateScratchDataSizeInBytes } else { info.ScratchDataSizeInBytes };
            let title_scratch = match job.scratch {
                // (an update made a full build needs the full build's scratch, maybe more than
                // the title gave it)
                Some((gpu, range)) => match access.recheck_scratch(dest, gpu, range, need) {
                    Some(at) => Some(at),
                    None => continue,
                },
                None => None,
            };
            let (holds, ranges) = instances.map_or((None, None), |t| (Some(t.live.holds.clone()), Some(t.live.ranges.clone())));
            let instance_descs = instances.map_or(0, |t| t.gpu);
            let inputs = host_inputs(job.top, flags, job.count, &job.geometries, instance_descs);
            // Keep the driver allocation outside the structure map's write lock.
            let post_for_job = compaction_buffer(&post, flags, || post_build(max_slots));
            // A bottom level's copy: in its own range again where its structure is built in
            // place and the range is large enough, else in a new one.
            let range = if job.top {
                target.array.clone()
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = previous
                    .as_ref()
                    .filter(|s| !s.top && s.gpu == target.gpu)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= len);
                if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else {
                    allocate(len, triangles, false)
                }
            };
            let counter = match (rehydrate, job.top, updating) {
                (true, ..) => C_REHYDRATES,
                (_, true, _) => C_TOPS,
                (_, _, true) => C_UPDATES,
                _ => C_BUILDS,
            };
            accepted.push(AcceptedBuild {
                k,
                dest: job.dest,
                previous: previous.as_ref().map(|s| s.build),
                title_scratch,
                need,
                post: post_for_job,
                updating,
                counter,
                desc: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: target.gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: source.filter(|_| updating).map_or(0, |s| s.0),
                    ScratchAccelerationStructureData: 0,
                },
                structure: Structure {
                    resource: target.resource,
                    gpu: target.gpu,
                    size,
                    lease: target.lease,
                    span: target.span,
                    top: job.top,
                    updatable: flags & 0x1 != 0,
                    build_flags: flags & !0x20,
                    geom_sig,
                    holds,
                    range,
                    ranges,
                    compactable: false,
                    compacted: None,
                    updated: None,
                    slot: target.slot,
                },
            });
        }
        publish_builds(&mut accepted, &mut published_into, &mut access);
    }
    #[cfg(feature = "diagnostics")]
    for (k, updating) in published {
        let job = &mut jobs[k];
        if job.top {
            if let Some((_, t)) = tables.iter().find(|(i, _)| *i == k) {
                count_instances(&job.described, &t.live.table, &t.live.offsets);
            }
            let described = Arc::new(std::mem::take(&mut job.described));
            with(&TOPS, |m| {
                let builds = m.entry(job.dest).or_default();
                builds.push_front(described);
                builds.truncate(KEPT_BUILDS);
            });
        } else {
            let how = match (rehydrate, updating, job.flags & 0x20 != 0) {
                (true, ..) => "rehydrated",
                (_, true, _) => "updated",
                (_, false, true) => "built (an update without a structure)",
                _ => "built",
            };
            let geometries = job
                .geometries
                .iter()
                .enumerate()
                .map(|(g, d)| {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let t = unsafe { d.Anonymous.Triangles };
                    Geometry {
                        vertex_format: t.VertexFormat.0 as u32,
                        stride: t.VertexBuffer.StrideInBytes,
                        vertices: t.VertexCount,
                        index_format: t.IndexFormat.0 as u32,
                        indices: t.IndexCount,
                        transform: t.Transform3x4 != 0,
                        packed: job.decodes.iter().any(|x| x.0 == g),
                        quantised: job.positions.iter().any(|x| x.0 == g),
                        opaque: d.Flags.0 & 1 != 0,
                        source: job.sources[g],
                    }
                })
                .collect();
            with(&MADE, |m| m.insert(job.dest, Made { how: how.to_owned(), geometries }));
        }
    }
    let post = post.into_inner().flatten().filter(|_| slots != 0);
    // A batch that builds nothing has only run decoders into buffers of its own.
    let finish_preparation = |passes: bool| {
        for w in &written {
            l.keep(w);
        }
        if passes {
            // SAFETY: an open list with preparation dispatches to order.
            unsafe {
                if scoped_uav() {
                    l.list.ResourceBarrier(&scoped_uav_barriers(written.iter()));
                } else {
                    l.list.ResourceBarrier(&[uav_barrier()]);
                }
            }
        }
        passes
    };
    if descs.is_empty() {
        return finish_preparation(passes);
    }
    // The layer's scratch, for a rehydrate call's builds.
    SCRATCH_MOST.fetch_max(scratch_len, Ordering::Relaxed);
    let scratch = if scratch_len == 0 {
        None
    } else {
        let Some(scratch) = buffer(scratch_len, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch") else {
            // Dropping the recording, never attached, takes exactly these builds back.
            drop(recording);
            return finish_preparation(passes);
        };
        Some(scratch)
    };
    l.hold(Box::new(access));
    l.note_rt_write();
    // The instance arrays of the builds accepted.
    let mut instances_prepared = InstanceBatch::default();
    let mut bound_table = None;
    let mut table_cursor = 0;
    // (the recording's writes are the builds of `descs`, in the same order: [`publish_builds`])
    for ((_, k, _), (_, g)) in descs.iter().zip(&recording.writes) {
        let Some(table) = next_indexed(&tables, &mut table_cursor, *k) else { continue };
        let job = &jobs[*k];
        let (Some((source, bias)), Some(array)) = (job.instances, g.range.as_ref().filter(|_| g.top)) else { continue };
        let addresses = table.addresses;
        let (first, synchronize) = instances_prepared.push(array.at, passes);
        if first {
            ready.copies.instances.bind(l);
            l.keep(&ready.counts);
        }
        let array_gpu = ready.copies.gpu + array.at;
        // SAFETY: an open list, live buffers.
        unsafe {
            let constants = [job.count, table.live.entries, bias, 0];
            l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.list.SetComputeRootShaderResourceView(1, source - u64::from(bias));
            if bound_table != Some(addresses) {
                l.list.SetComputeRootShaderResourceView(2, addresses[0]);
                l.list.SetComputeRootShaderResourceView(3, addresses[1]);
                bound_table = Some(addresses);
            }
            l.list.SetComputeRootUnorderedAccessView(4, table.gpu);
            if first {
                l.list.SetComputeRootUnorderedAccessView(5, ready.counts_gpu + u64::from(beer_shader::emit::sites::RT_COUNTS) * 4);
            }
            l.list.SetComputeRootUnorderedAccessView(6, array_gpu);
            match synchronize {
                InstanceWait::None => {}
                // The title may have made the input descriptors by compute.
                InstanceWait::PriorWork if !scoped_uav() => l.list.ResourceBarrier(&[uav_barrier()]),
                InstanceWait::PriorWork => {
                    l.list.ResourceBarrier(&scoped_uav_barriers([&ready.copies._pool, &table.out, &ready.counts]))
                }
                InstanceWait::SameArray => l.list.ResourceBarrier(&[pool_uav_barrier(&ready.copies._pool)]),
            }
            l.list.Dispatch(job.count.div_ceil(64), 1, 1);
        }
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        passes = true;
        written.push(table.out.clone());
    }
    if !written.is_empty() {
        let barriers: Vec<_> = written
            .iter()
            .map(|w| transition(w, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE))
            .collect();
        // SAFETY: an open list, live buffers in unordered access.
        unsafe { l.list.ResourceBarrier(&barriers) };
        for w in &written {
            l.keep(w);
        }
    }
    // SAFETY: a live buffer.
    let base = scratch.as_ref().map_or(0, |s| unsafe { s.GetGPUVirtualAddress() });
    // A preparation pass at the batch's start already ordered prior title work; the output
    // transitions above order the decoded build inputs.
    let mut before = Vec::new();
    if !passes {
        // Unknown title inputs, earlier traversals, scratch and the position pool's reads:
        // global, unless the scoped barriers are asked for.
        if scoped_uav() {
            before.extend(uav_barriers_or_global(build_resources.iter().chain(scratch.iter())));
        } else {
            before.push(uav_barrier());
        }
    } else if !instances_prepared.arrays.is_empty() {
        // The instance arrays are read by nothing in the builds; the pool and the counts are
        // ordered with what the builds' copies write next.
        before.extend(prepared_barriers(&ready.copies._pool, &ready.counts));
    }
    if let Some(p) = &post {
        before.push(transition(&p.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
    }
    if !before.is_empty() {
        // SAFETY: an open list; the post-build buffer starts in common.
        unsafe { l4.ResourceBarrier(&before) };
    }
    l.used_pipeline_static("[layer: host ray-tracing builds]");
    // The copies of the positions, from what the builds read.
    if !writes.is_empty() {
        write_copies(&ready.copies, l, &jobs, &writes);
        passes = true;
    }
    crate::cardzones::own(l, "layer: ray-tracing structure builds");
    // SAFETY: an open list; the structures, scratch and inputs live while the list holds
    // them; the geometry descriptions live through the calls.
    unsafe {
        // (the post-build buffer's GPU address: a live buffer)
        let post_gpu = post.as_ref().map_or(0, |p| p.resource.GetGPUVirtualAddress());
        // Whether any build's scratch is the title's (its resource is not known here, so an
        // inter-build barrier then stays global).
        let title_scratch = build_memory.iter().any(|(at, ..)| at.is_ok());
        let mut batch = (descs.len() > 1).then(BuildBatch::default);
        for ((desc, k, slot), (at, scratch_size, result_size)) in descs.iter_mut().zip(build_memory) {
            desc.ScratchAccelerationStructureData = match at {
                Ok(title) => title,
                Err(offset) => base + offset,
            };
            if batch.as_mut().is_some_and(|batch| {
                batch.push_reading(
                    jobs[*k].top,
                    desc.DestAccelerationStructureData,
                    result_size,
                    desc.ScratchAccelerationStructureData,
                    scratch_size,
                    desc.SourceAccelerationStructureData,
                )
            }) {
                l4.ResourceBarrier(&build_barriers(&build_resources, scratch.as_ref(), title_scratch));
            }
            let info = slot.map(|s| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: post_gpu + 8 * u64::from(s),
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            });
            l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref));
        }
        // Also orders the shared position and instance pool, the counts, the title's scratch
        // and later title writes to inputs read here.
        let mut after = if scoped_uav() {
            uav_barriers_or_global(build_resources.iter().chain(scratch.iter()))
        } else {
            vec![uav_barrier()]
        };
        if let Some(p) = &post {
            after.push(transition(&p.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE));
        }
        l4.ResourceBarrier(&after);
    }
    recording.attach(l);
    give_sizes(l, post.as_ref(), &jobs, &descs);
    if let Some(scratch) = &scratch {
        l.keep(scratch);
    }
    drop(jobs);
    passes
}

// ---- copies ----

/// [`super::copied`] with generations: the copy is sized against a generation that is kept,
/// and its order against the source's writers made sure of under [`MAP`] and [`COPY_ACCESS`]
/// before either native copy is recorded.
pub(super) fn copied(ready: &Ready, list: usize, dest: u64, source: u64, compacting: bool) {
    // Never hold the map over the title's arena entries ([`placed`]).
    let sized = map_read().as_ref().and_then(|m| m.get(&source)).map(|versions| {
        let from = versions.latest().unwrap().clone();
        let access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        let plan = copy_plan(versions, access.get(&source), from.size, compacting && from.compactable, Structure::compacted_size);
        if compacting && plan.compact.is_none() {
            C[if from.compactable { C_COMPACT_UNREAD } else { C_COMPACT_UNFLAGGED }].fetch_add(1, Ordering::Relaxed);
        }
        (plan, from)
    });
    let Some((CopyPlan { compact, size, keep_query }, from)) = sized else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        discard(dest);
        return;
    };
    // At the destination, in its block, when it fits the range the title gave it.
    let Some(placement) = placed(dest, size, from.top, if compact.is_some() { "a compaction copy" } else { "a copy" }) else {
        return;
    };
    let previous = current(dest);
    let target = match placement {
        Placement::Block(block, span, range) if from.top && super::topslots::publish_after_fence() => {
            super::topslots::copy_target(dest, &block, span, range, size, from.range.as_ref().map_or(0, |r| r.len))
        }
        Placement::Block(block, span, _) => Some(super::topslots::Target {
            resource: block,
            gpu: dest,
            lease: None,
            span,
            room: size,
            slot: None,
            array: None,
        }),
        Placement::Slab => Lease::take(size).map(Arc::new).map(|lease| super::topslots::Target {
            resource: lease.resource.clone(),
            gpu: lease.gpu,
            room: lease.len,
            lease: Some(lease),
            span: None,
            slot: None,
            array: None,
        }),
    };
    let Some(target) = target else {
        discard(dest);
        return;
    };
    if !disjoint_copy(from.gpu, from.size, target.gpu, size) {
        return;
    }
    // A copied top level and its later builds use the same instance array, also when the
    // first list to bind it was recorded before a refit.
    let range = from.range.as_ref().and_then(|f| {
        if from.top {
            // (a buffer of a rotation has an array of its own, made for this copy)
            if target.slot.is_some() { target.array.clone().filter(|r| r.len >= f.len) } else { instance_array_for(dest, f.len) }
        } else {
            previous
                .as_ref()
                .filter(|s| !s.top)
                .and_then(|s| s.range.clone())
                .filter(|r| r.len >= f.len)
                .or_else(|| allocate(f.len, f.triangles, false))
        }
    });
    if from.top && from.range.is_some() && range.is_none() {
        discard_previous(dest, previous.as_ref());
        return;
    }
    let done = crate::list::with_recording(list as crate::object::This, |l, state| {
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            discard_previous(dest, previous.as_ref());
            return;
        };
        let (from_gpu, top, holds) = (from.gpu, from.top, from.holds.clone());
        let (build_flags, geom_sig) = (from.build_flags, from.geom_sig);
        // A compacted structure takes updates as its source did and is not compacted again.
        // A clone keeps the flags, and only size queries no writer can change.
        let (updatable, compactable, compacted, updated) = match compact {
            Some(_) => (from.updatable, false, None, None),
            None if keep_query => (from.updatable, from.compactable, from.compacted.clone(), from.updated.clone()),
            None => (from.updatable, from.compactable, None, None),
        };
        let from_resource = from.resource.clone();
        let from_range = from.range.clone();
        let resource = target.resource.clone();
        let gpu = target.gpu;
        let mut recording = Recordings::default();
        let mut access = ListAccess::new(l.id());
        {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            // The same address, flags and size say nothing after a free and a new use: the
            // generation the copy was sized against must still stand at both ends.
            if m.get(&dest).map(|s| s.build) != previous.as_ref().map(|s| s.build) {
                return;
            }
            let Some(src) = m.get(&source).filter(|s| s.build == from.build) else {
                C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
                drop(guard);
                discard_previous(dest, previous.as_ref());
                return;
            };
            if compact.is_some() && src.compacted_size() != compact {
                drop(guard);
                discard_previous(dest, previous.as_ref());
                return;
            }
            if !access.copy(source, src, dest) {
                C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
                return;
            }
            recording.prior.push(from.clone());
            recording.put(
                m,
                dest,
                access.list,
                Structure {
                    resource: resource.clone(),
                    gpu,
                    size,
                    lease: target.lease,
                    span: target.span,
                    top,
                    updatable,
                    build_flags,
                    geom_sig,
                    holds,
                    range: range.clone(),
                    ranges: from.ranges.clone(),
                    compactable,
                    compacted,
                    updated,
                    slot: target.slot,
                },
            );
        }
        l.hold(Box::new(access));
        let how = if compact.is_some() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        let copy_positions = from_range.is_some() && range.is_some();
        let (pre_targets, pre_len) = pre_copy_uav_targets(&from_resource, &resource, copy_positions.then_some(&ready.copies._pool));
        let pre_barriers = pre_targets.map(pool_uav_barrier);
        l.note_rt_write();
        // SAFETY: an open list; both structures (and the process-lifetime positions pool)
        // live while the list holds them (the recording holds both generations).
        unsafe {
            l4.ResourceBarrier(&pre_barriers[..pre_len]);
            l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how);
        }
        if let (Some(f), Some(r)) = (&from_range, &range) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            state.host_compute_lost();
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: an open list; UAV barriers on the written structure (and the pool if copied).
        unsafe {
            if copy_positions {
                l4.ResourceBarrier(&[pool_uav_barrier(&resource), pool_uav_barrier(&ready.copies._pool)]);
            } else {
                l4.ResourceBarrier(&[pool_uav_barrier(&resource)]);
            }
        }
        recording.attach(l);
        if let Some(n) = compact {
            C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
            C[C_COMPACTED_FROM].fetch_add(from.size, Ordering::Relaxed);
            C[C_COMPACTED_TO].fetch_add(n, Ordering::Relaxed);
        }
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(dest, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m.get(&source).map(|f| f.geometries.clone()).unwrap_or_default();
                m.insert(dest, Made { how: format!("copied from {source:#x}"), geometries });
            });
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// Half-open card ranges after slab and arena translation: whether they do not meet. Overflow
/// and empty sizes are refused rather than wrapped into ranges that seem apart.
pub(super) fn disjoint_copy(source: u64, source_size: u64, dest: u64, dest_size: u64) -> bool {
    source_size != 0
        && dest_size != 0
        && source
            .checked_add(source_size)
            .zip(dest.checked_add(dest_size))
            .is_some_and(|(src_end, dst_end)| src_end <= dest || dst_end <= source)
}

#[cfg(test)]
mod generation_tests {
    use super::{COPY_ACCESS, CopyAccess, CopySource, Generation, ListAccess, Versions, copy_plan};
    use std::sync::Arc;

    #[test]
    fn readers_keep_complete_a_b_c_owners_across_two_rebuilds() {
        // Stand-ins for a buffer, lease, span, bottom-level set, positions and instance array.
        let owner = || std::array::from_fn::<_, 6, _>(|_| Arc::new(()));
        let mut v = Versions::<[Arc<()>; 6]>::new();
        let a = v.record(owner());
        let a_refs = a.data.each_ref().map(Arc::downgrade);
        let (first, _) = v.submit(&a, false).unwrap();
        let b = v.record(owner());
        let b_refs = b.data.each_ref().map(Arc::downgrade);
        let c = v.record(owner());
        assert_eq!(a.allocation, c.allocation);
        assert_ne!(b.build, c.build);
        assert!(v.publish(&a, first));
        let reader: Vec<_> = v.readers().cloned().collect();
        assert_eq!(reader.len(), 3);
        let (second, previous) = v.submit(&b, false).unwrap();
        assert!(Arc::ptr_eq(previous.as_ref().unwrap(), &a));
        assert!(v.publish(&b, second));
        assert!(!v.publish(&a, first));
        assert!(Arc::ptr_eq(v.latest().unwrap(), &c));
        let (third, prior) = v.submit(&c, false).unwrap();
        assert!(v.publish(&c, third));
        assert!(!v.publish(&b, second));
        drop((a, b, previous, prior));
        assert!(a_refs.iter().chain(&b_refs).all(|r| r.upgrade().is_some()));
        drop(reader);
        assert!(a_refs.iter().chain(&b_refs).all(|r| r.upgrade().is_none()));
        assert_eq!(v.readers().count(), 1);
    }

    #[test]
    fn delayed_submission_and_replay_publish_in_gpu_order() {
        let mut v = Versions::<&str>::new();
        let b = v.record("delayed");
        let c = v.record("first submitted");
        let (c1, _) = v.submit(&c, false).unwrap();
        assert_eq!(v.data, "first submitted");
        let (b1, old) = v.submit(&b, false).unwrap();
        assert!(Arc::ptr_eq(&old.unwrap(), &c));
        assert_eq!(v.data, "delayed");
        assert!(v.publish(&b, b1));
        assert!(!v.publish(&c, c1));
        let (c2, _) = v.submit(&c, true).unwrap();
        assert!(!v.publish(&c, c1));
        assert!(!v.publish(&b, b1));
        assert!(v.publish(&c, c2));
    }

    #[test]
    fn continuous_rebuilds_publish_with_two_submissions_in_flight() {
        let mut v = Versions::<usize>::new();
        let mut frames = Vec::new();
        for i in 0..12 {
            let g = v.record(i);
            let (submission, _) = v.submit(&g, false).unwrap();
            frames.push((g, submission));
            if i >= 2 {
                let (completed, fence) = &frames[i - 2];
                assert!(v.publish(completed, *fence));
                assert_eq!(v.published, submission - 2);
                assert!(!v.publish(completed, *fence));
            }
        }
    }

    #[test]
    fn foreign_tlas_uses_submitted_blas_while_replacement_can_be_cancelled() {
        let mut v = Versions::<u64>::new();
        let standing = v.record_on(0x1000, false, 1);
        assert!(v.for_list(2).is_none());
        v.submit(&standing, false).unwrap();
        let replacement = v.record_on(0x2000, true, 2);
        let other = v.record_on(0x3000, true, 3);
        assert!(Arc::ptr_eq(v.for_list(2).unwrap(), &replacement));
        let foreign = v.for_list(4).unwrap().clone();
        assert!(Arc::ptr_eq(&foreign, &standing));
        v.take_pending(&replacement).unwrap();
        assert!(Arc::ptr_eq(v.for_list(2).unwrap(), &standing));
        v.submit(&other, false).unwrap();
        assert!(Arc::ptr_eq(v.for_list(4).unwrap(), &other));
        assert_eq!(foreign.data, 0x1000);
    }

    #[test]
    fn rejected_title_scratch_preserves_submitted_and_unrelated_pending_builds() {
        let mut v = Versions::<u64>::new();
        let standing = v.record_on(4096, false, 1);
        let (submission, _) = v.submit(&standing, false).unwrap();
        let pending = v.record_on(2048, true, 2);
        let mut access = ListAccess::new(0x5C2A_0003);
        let (dest, other) = (0x5C2A_7100, 0x5C2A_7200);
        assert!(access.write(&mut COPY_ACCESS.lock().unwrap(), other));
        let mut prepare = |scratch: Option<(u64, u64)>| {
            let (gpu, range) = scratch?;
            assert!(access.write(&mut COPY_ACCESS.lock().unwrap(), dest));
            // The first refit fits, but recording now needs a full build.
            access.recheck_scratch(dest, gpu, range, 1024)?;
            Some(v.record_on(1024, true, 3))
        };
        assert!(prepare(super::checked_title_scratch(0, 4096, 256)).is_none());
        assert!(prepare(super::checked_title_scratch(0x1001, 1024, 256)).is_none());
        assert!(prepare(super::checked_title_scratch(0x1000, 512, 256)).is_none());
        assert!(!COPY_ACCESS.lock().unwrap().contains_key(&dest));
        assert!(COPY_ACCESS.lock().unwrap().contains_key(&other));
        assert!(Arc::ptr_eq(v.for_list(3).unwrap(), &standing));
        assert!(Arc::ptr_eq(v.latest().unwrap(), &pending));
        assert_eq!(v.pending.len(), 1);
        assert!(v.publish(&standing, submission));
        assert_eq!(super::checked_title_scratch(0x1000, 1024, 1024), Some((0x1000, 1024)));
        drop(access);
        assert!(!COPY_ACCESS.lock().unwrap().contains_key(&other));
    }

    #[test]
    fn cancelled_larger_rehydrate_keeps_the_standing_lease() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let a = v.record((256, Arc::new(())));
        let lease = Arc::downgrade(&a.data.1);
        v.submit(&a, false).unwrap();
        drop(a);
        // A scratch failure drops the recording never attached, just as a list reset does.
        let b = v.record_writer((512, Arc::new(())), true);
        assert_ne!(v.submitted.as_ref().unwrap().allocation, b.allocation);
        let larger = Arc::downgrade(&b.data.1);
        v.take_pending(&b).unwrap();
        drop(b);
        assert_eq!(v.data.0, 256);
        assert!(Arc::ptr_eq(&v.data.1, &lease.upgrade().unwrap()));
        assert!(larger.upgrade().is_none());

        let delayed = v.record_writer((512, Arc::new(())), true);
        let committed = v.record_writer((1024, Arc::new(())), true);
        v.submit(&committed, false).unwrap();
        assert!(v.take_pending(&delayed).is_none());
        assert!(v.submit(&delayed, false).is_none());
        assert!(lease.upgrade().is_none());
        assert_eq!(v.data.0, 1024);
    }

    #[test]
    fn cancelling_a_smaller_source_cannot_leave_an_undersized_tlas_copy() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let mut access = CopyAccess::default();
        let a = v.record_on((4096, Arc::new(())), false, 1);
        v.submit(&a, false).unwrap();
        let b = v.record_on((256, Arc::new(())), false, 2);
        assert_eq!(v.data.0, 256);
        assert!(!Arc::ptr_eq(&a.data.1, &b.data.1));
        // No native command or destination can be recorded from B on list 3.
        assert_eq!(access.read(&v, 3), None);
        v.take_pending(&b).unwrap();
        let withdrawn = Arc::downgrade(&b.data.1);
        drop(b);
        assert!(withdrawn.upgrade().is_none());
        assert_eq!(access.read(&v, 3), Some(CopySource::Pinned));
        assert_eq!(v.data.0, 4096);
        assert!(Arc::ptr_eq(&v.data.1, &a.data.1));
        // A later rebuild cannot change the source encoded, even submitted again.
        assert!(!access.write(4));
    }

    #[test]
    fn reordered_copy_requires_a_guaranteed_writer_and_its_blas_owners() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        let a = v.record_on((4096, Arc::new(())), false, 1);
        v.submit(&a, false).unwrap();
        assert!(access.write(2));
        let b = v.record_on((256, Arc::new(())), false, 2);
        assert_eq!(access.read(&v, 3), None);
        // Only B's own list can make sure the smaller build runs before its copy.
        assert_eq!(access.read(&v, 2), Some(CopySource::SameList));
        let copy = v.data.clone();
        assert_eq!(copy.0, 256);
        assert!(Arc::ptr_eq(&copy.1, &b.data.1));
        assert!(!Arc::ptr_eq(&copy.1, &a.data.1));
        v.submit(&b, false).unwrap();
        // The older list can still run A again between recording and submission.
        assert_eq!(access.read(&v, 3), None);
        v.submit(&a, true).unwrap();
        assert_eq!(v.data.0, 4096);
        assert!(Arc::ptr_eq(&v.data.1, &a.data.1));
        v.submit(&b, true).unwrap();
        assert!(Arc::ptr_eq(&v.data.1, &copy.1));
    }

    #[test]
    fn replayable_single_writer_compaction_uses_a_full_size_clone() {
        let mut v = Versions::<std::cell::Cell<u64>>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        let source = v.record_on(std::cell::Cell::new(256), false, 1);
        v.submit(&source, false).unwrap();
        assert_eq!(access.read(&v, 2), Some(CopySource::Pinned));
        let plan = copy_plan(&v, Some(&access), 4096, true, |_| panic!("the query can still change"));
        assert_eq!(plan.compact, None);
        assert_eq!(plan.size, 4096);
        assert!(!plan.keep_query);
        v.submit(&source, true).unwrap();
        source.data.set(2048);
        assert!(plan.size >= source.data.get());

        // Once the writer is reset the last query is safe to use.
        access.writers.clear();
        let plan = copy_plan(&v, Some(&access), 4096, true, |n| Some(n.get()));
        assert_eq!(plan.compact, Some(2048));
        assert_eq!(plan.size, 2048);
        let clone = copy_plan(&v, Some(&access), 4096, false, |_| panic!("a clone"));
        assert!(clone.keep_query);
        assert_eq!(clone.size, 4096);
    }

    #[test]
    fn cross_list_copy_cannot_sample_an_intermediate_replay_writer() {
        let mut v = Versions::<usize>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        assert!(access.write(1));
        let a = v.record_on(256, false, 1);
        let b = v.record_on(4096, false, 1);
        v.submit(&a, false).unwrap();
        v.submit(&b, false).unwrap();
        v.submit(&a, true).unwrap();
        assert!(v.pending.is_empty());
        assert_eq!(access.read(&v, 2), None);
        v.submit(&b, true).unwrap();
        assert_eq!(v.data, 4096);
    }

    #[test]
    fn cross_list_copy_pins_release_independently_on_reset() {
        let (src, dst) = (0x5C2A_1000, 0x5C2A_2000);
        let mut v = Versions::<usize>::new();
        let a = v.record_on(4096, false, 1);
        v.submit(&a, false).unwrap();
        let mut first = ListAccess::new(0x5C2A_0002);
        let mut second = ListAccess::new(0x5C2A_0004);
        assert!(first.copy(src, &v, dst));
        assert!(second.copy(src, &v, dst + 4096));
        drop(first);
        let mut next = ListAccess::new(0x5C2A_0005);
        assert!(!next.write(&mut COPY_ACCESS.lock().unwrap(), src));
        drop(second);
        assert!(next.write(&mut COPY_ACCESS.lock().unwrap(), src));
        drop(next);
        let active = COPY_ACCESS.lock().unwrap();
        for at in [src, dst, dst + 4096] {
            assert!(!active.contains_key(&at));
        }
    }

    #[test]
    fn pending_replacement_keeps_publication_until_commit() {
        let mut v = Versions::<usize>::new();
        let first = v.record(1);
        let (fence, _) = v.submit(&first, false).unwrap();
        let next = v.record(2);
        let (later, _) = v.submit(&next, false).unwrap();
        let replacement = v.record_writer(3, true);
        assert!(v.publish(&first, fence));
        let (new_fence, _) = v.submit(&replacement, false).unwrap();
        assert!(!v.publish(&next, later));
        assert!(v.publish(&replacement, new_fence));
    }

    #[test]
    fn resetting_unsubmitted_lists_does_not_resurrect_cancelled_writers() {
        let mut v = Versions::<char>::new();
        let a = v.record('A');
        let (fence, _) = v.submit(&a, false).unwrap();
        let b = v.record('B');
        let c = v.record('C');
        v.take_pending(&b).unwrap();
        assert_eq!(v.data, 'C');
        v.take_pending(&c).unwrap();
        assert_eq!(v.data, 'A');
        assert!(v.submit(&b, false).is_none());
        assert!(v.submit(&c, false).is_none());
        assert!(v.publish(&a, fence));
        assert!(v.take_pending(&a).is_none());
        let mut unbuilt = Versions::<char>::new();
        let first = unbuilt.record('X');
        unbuilt.take_pending(&first).unwrap();
        assert!(unbuilt.latest().is_none());
        assert!(unbuilt.submit(&first, false).is_none());
    }

    #[test]
    fn free_before_remake_and_same_address_reuse_invalidate_every_old_callback() {
        let mut map = std::collections::BTreeMap::<u64, Versions<u64>>::new();
        let dest = 0x1000_u64;
        let slot = map.entry(dest).or_insert_with(Versions::new);
        let first = slot.record(dest);
        let delayed = slot.record(dest);
        let (fence, _) = slot.submit(&first, false).unwrap();
        let can_publish = |m: &mut std::collections::BTreeMap<u64, Versions<u64>>, g: &Generation<u64>| {
            m.get_mut(&dest).is_some_and(|s| s.publish(g, fence))
        };
        assert!(can_publish(&mut map, &first));
        map.remove(&dest);
        assert!(!can_publish(&mut map, &first));
        let replacement = map.entry(dest).or_insert_with(Versions::new);
        let copy = replacement.record(dest);
        assert_ne!(first.allocation, copy.allocation);
        assert_eq!(replacement.submit(&copy, false).unwrap().0, fence);
        assert!(replacement.submit(&delayed, false).is_none());
        assert!(replacement.submit(&first, true).is_none());
        assert!(!can_publish(&mut map, &first));
        assert!(can_publish(&mut map, &copy));
    }

    /// Off, a record replaced at once is dropped at once, and what it owned with it, as before.
    #[test]
    fn recorded_and_submitted_at_once_drops_the_replaced_owner_at_once() {
        let mut v = Versions::<Arc<()>>::new();
        let a = v.record(Arc::new(()));
        let first = Arc::downgrade(&a.data);
        let (_, none) = v.submit(&a, false).unwrap();
        assert!(none.is_none());
        drop(a);
        let b = v.record(Arc::new(()));
        let (_, replaced) = v.submit(&b, false).unwrap();
        drop(b);
        assert!(first.upgrade().is_some(), "the replaced record is handed back");
        drop(replaced);
        assert!(first.upgrade().is_none(), "and goes when it is dropped");
        assert_eq!(v.readers().count(), 1);
        assert!(v.pending.is_empty());
    }

    #[test]
    fn copies_require_disjoint_resolved_gpu_ranges_in_both_directions() {
        use super::disjoint_copy;
        assert!(disjoint_copy(0x1000, 0x100, 0x1100, 0x100));
        assert!(disjoint_copy(0x1100, 0x100, 0x1000, 0x100));
        assert!(!disjoint_copy(0x1000, 0x200, 0x1100, 0x100));
        assert!(!disjoint_copy(0x1100, 0x100, 0x1000, 0x200));
        assert!(!disjoint_copy(0x1000, 0, 0x2000, 0x100));
        assert!(!disjoint_copy(u64::MAX - 0x10, 0x100, 0x1000, 0x100));
    }
}

#[cfg(test)]
mod cpu_tests {
    use super::{
        COPY_ACCESS, DestBatch, Generation, HEAP_SLOTS, ListAccess, LiveCache, SLOTS_EPOCH, Titles, Versions, heap_slots_changed,
        readers_into, slots_snapshot, still_previous, take_stale_tables,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    /// Every change of the heap slots moves the epoch a snapshot is read at (with the
    /// generations: nothing reads it without them), so `heap_structures` reads the slots again
    /// after its cold path only when something changed them.
    #[test]
    fn slot_changes_invalidate_the_snapshot_epoch() {
        let (_, before) = slots_snapshot();
        drop(heap_slots_changed(true));
        let (_, after) = slots_snapshot();
        assert!(after > before, "a change moves the epoch");
        drop(heap_slots_changed(false));
        assert_eq!(slots_snapshot().1, after, "without the generations the epoch is not touched");
        let _held = HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(SLOTS_EPOCH.load(Ordering::Relaxed) >= after);
    }

    /// Tables go only once older than the count seen one sweep before, never while the
    /// cache is busy, and an empty cache is left alone.
    #[test]
    fn stale_tables_go_one_sweep_after_the_bottom_levels_changed() {
        use std::sync::RwLock;
        use std::sync::atomic::AtomicU64;
        let cache = RwLock::new(LiveCache::<u32>::new());
        let previous = AtomicU64::new(0);
        drop(cache.write().unwrap().put(5, None, Arc::new(1)));
        assert!(take_stale_tables(&cache, 5, &previous).is_none(), "first sweep: nothing seen before");
        assert!(take_stale_tables(&cache, 5, &previous).is_none(), "made at the count in use");
        assert!(take_stale_tables(&cache, 7, &previous).is_none(), "changed since the last sweep only");
        {
            let _busy = cache.read().unwrap();
            assert!(take_stale_tables(&cache, 7, &previous).is_none(), "busy: skipped");
        }
        let old = take_stale_tables(&cache, 7, &previous).expect("stale one sweep later");
        assert_eq!(old.get(5, 0).as_deref(), Some(&1));
        assert!(cache.read().unwrap().get(7, 0).is_none());
        assert!(take_stale_tables(&cache, 9, &previous).is_none(), "an empty cache stays");
    }

    #[test]
    fn titles_deduplicate_inline_and_past_the_inline_window() {
        let mut t = Titles::default();
        for i in 0..40u64 {
            assert!(t.insert(i * 0x100));
        }
        for i in 0..40u64 {
            assert!(!t.insert(i * 0x100), "a repeat of {i}");
        }
        let mut all: Vec<_> = t.iter().collect();
        all.sort_unstable();
        assert_eq!(all, (0..40u64).map(|i| i * 0x100).collect::<Vec<_>>());
    }

    /// The readers kept are the newest, every other outstanding generation and the one
    /// shown, each once.
    #[test]
    fn readers_into_appends_outstanding_and_published_once() {
        let mut v: Versions<u32> = Versions::new();
        let a = v.record_on(1u32, false, 1);
        assert!(v.submit(&a, false).is_some());
        let b = v.record_on(2u32, false, 2);
        let mut held: smallvec::SmallVec<[Arc<Generation<u32>>; 8]> = smallvec::SmallVec::new();
        readers_into(&v, Some(&a), &mut held);
        assert_eq!(held.len(), 2);
        assert!(Arc::ptr_eq(&held[0], &b));
        assert!(Arc::ptr_eq(&held[1], &a));
        // A second title adds its own without checking against the first's.
        let mut w: Versions<u32> = Versions::new();
        let c = w.record_on(3u32, false, 1);
        let published = Arc::new(Generation { allocation: 0, build: 0, list: 0, data: 9u32 });
        readers_into(&w, Some(&published), &mut held);
        assert_eq!(held.len(), 4);
        assert!(Arc::ptr_eq(&held[2], &c));
        assert!(Arc::ptr_eq(&held[3], &published));
    }

    /// Two lists recording top levels at one map state keep their own scoped tables; a
    /// shared one serves every list; a newer state lets go of all older ones.
    #[test]
    fn live_cache_keeps_scoped_tables_per_list() {
        let mut c = LiveCache::<u32>::new();
        assert!(c.put(5, Some(1), Arc::new(10)).is_empty());
        assert!(c.put(5, Some(2), Arc::new(20)).is_empty());
        assert_eq!(c.get(5, 1).as_deref(), Some(&10));
        assert_eq!(c.get(5, 2).as_deref(), Some(&20));
        assert!(c.get(5, 3).is_none());
        assert!(c.get(6, 1).is_none(), "a newer map state misses");
        // The same list again replaces only its own entry.
        assert_eq!(c.put(5, Some(1), Arc::new(11)).len(), 1);
        assert_eq!(c.get(5, 2).as_deref(), Some(&20));
        // More lists than entries: the oldest go in turn, the others stay.
        for list in 3..=5 {
            c.put(5, Some(list), Arc::new(list as u32 * 10));
        }
        assert_eq!(c.scoped.iter().flatten().count(), super::LIVE_SCOPED);
        // A newer state: everything older is let go of.
        let old = c.put(6, None, Arc::new(60));
        assert_eq!(old.len(), super::LIVE_SCOPED);
        assert_eq!(c.get(6, 42).as_deref(), Some(&60));
        // A table made from an older map than one kept is not kept.
        let stale = Arc::new(1);
        assert!(c.put(5, Some(1), stale).is_empty());
        assert!(c.get(5, 1).is_none());
        assert_eq!(c.get(6, 1).as_deref(), Some(&60));
    }

    #[test]
    fn destination_repeats_are_flagged() {
        let mut m: BTreeMap<u64, Versions<u32>> = BTreeMap::new();
        let a = m.entry(0x100).or_insert_with(Versions::new).record_on(1, false, 1);
        assert!(still_previous(&m, 0x100, Some(a.build)));
        assert!(still_previous(&m, 0x200, None));
        m.entry(0x200).or_insert_with(Versions::new).record_on(2, false, 2);
        assert!(!still_previous(&m, 0x200, None), "a newer writer stands");
        let mut dests = DestBatch::default();
        assert!(!dests.repeat(0x100));
        assert!(!dests.repeat(0x200));
        assert!(dests.repeat(0x100));
    }

    /// A build refused after its claim gives that one claim back, so a later copy from the
    /// structure by another list is not refused for a write that never happens; a second
    /// claim of the same list on the same name stays.
    #[test]
    fn rejected_build_gives_back_its_claim_for_a_later_cross_list_copy() {
        let (overtaken, twice) = (0x5C2B_0000_1000u64, 0x5C2B_0000_2000u64);
        let (ours, copier) = (0x5C2B_0001u64, 0x5C2B_0003u64);
        let mut access = ListAccess::new(ours);
        {
            let mut active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            for at in [overtaken, twice, twice] {
                assert!(access.write(&mut active, at));
            }
        }
        access.release(overtaken);
        access.release(twice);
        {
            let active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!active.contains_key(&overtaken), "the refused build's claim went back");
            assert_eq!(active[&twice].writers.as_slice(), [ours], "the other claim stays");
        }
        let mut v = Versions::<u32>::new();
        let g = v.record_on(1, false, 0x5C2B_0002);
        v.submit(&g, false).unwrap();
        let mut copy = ListAccess::new(copier);
        assert!(copy.copy(overtaken, &v, 0x5C2B_0000_9000));
        let mut refused = ListAccess::new(copier);
        assert!(!refused.copy(twice, &v, 0x5C2B_0000_A000));
        drop((copy, refused, access));
        let active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        for at in [overtaken, twice, 0x5C2B_0000_9000, 0x5C2B_0000_A000] {
            assert!(!active.contains_key(&at), "claims of {at:#x} left");
        }
    }
}
